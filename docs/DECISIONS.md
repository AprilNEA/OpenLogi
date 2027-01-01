# Decision log

Durable "why we did it this way" records that are not obvious from the code.
Add a dated entry when a non-obvious architectural or dependency decision is
made or revisited.

## 2026-12: The macOS injector posts its own events through one type

Each helper that posted a key, click, or scroll used to create, tag, and post
its `CGEvent` by hand, so a call site could miss the tag the hook skips our
events by, or the autorelease pool (#2893). `SyntheticEvent` now does all of it.

- **A press goes out only with its release.** Clicks and system hotkeys are
  built as a pair. If macOS cannot create one of the two events, the whole
  action is dropped: a lost click does less harm than a button or key that
  stays down.
- **Not covered: Space switches and media keys.** They need `objc2` types that
  the `core-graphics` crate cannot express, and they already post inside a pool.

## 2026-12: The MSI restarts the agent it stopped

On Windows a downloaded update used to install only through **Restart to
Update**; closing the window dropped it, and the next launch downloaded it
again. The engine now installs on quit, as Sparkle does on macOS. The MSI
terminates the agent to replace it, and after an install on quit no GUI is left
to start a new one, so remapping would stop until the next login or GUI start.

- **The installer starts the agent, not the updater.** Whoever stops the agent
  brings it back. That also covers silent upgrades with msiexec, which had the
  same gap.
- **On every upgrade at reduced UI, even if the agent was not running.** The
  package cannot tell: `RemoveExistingProducts` runs before its own
  `CloseApplication`, so the old package has already terminated the agent.
  In-app updates always have one running. A silent upgrade after the tray's Quit
  starts it again, which is the lesser harm.
- **Not at full UI.** There the final page's **Launch OpenLogi** checkbox is the
  user's answer.
- **Rejected: `RemoveExistingProducts` after `InstallInitialize`**, to look for
  the agent first. Windows Installer allows no scripted action before it there,
  and `CloseApplication` schedules one.

## 2026-11: Every deliberate exit of the agent quits the GUI

The agent is OpenLogi's lifetime: it is the always-on process, the GUI is
on-demand, and the menu-bar item can be hidden by preference. So a quit
addressed to the agent — the menu's Quit, an Apple-Event `quit` from
`osascript`, Activity Monitor, or a cask `uninstall`, and the binary
watcher's "the app was removed" — is the user quitting OpenLogi, and a GUI
left behind is not a harmless leftover: its unreachable→spawn reflex answers
the lost socket by kickstarting the agent again, undoing the quit — or, after
an uninstall, retrying a service whose binary is gone every 30 s. Until now
only the menu's Quit took the GUI along; `terminate:` and the uninstall exit
left it behind.

- **One call, three exits.** `tray::quit_gui` (macOS) and
  `tray_windows::quit_gui` (Windows) run before the agent requests its own
  graceful exit: from the menu's Quit, from `applicationShouldTerminate:`, and
  from the binary watcher's uninstall tick. Signals (`SIGTERM` from launchd,
  logout, or the stale-agent takeover) and the self-restart on update do not
  cascade: those have their own owner, and the GUI must survive a replacement.
- **A quit Apple Event to the running process, not a deep link.** macOS asks
  each running GUI (release and dev bundle id) through
  `NSRunningApplication::terminate`, as `osascript`'s `quit app` would. It
  addresses running instances only, so nothing is cold-launched just to be
  quit; it does not consult LaunchServices, so it reaches a GUI whose bundle
  is already in the Trash — which the `open openlogi://quit` dispatch the menu
  used could not promise; and `NSRunningApplication` is `Send + Sync`, so the
  binary watcher's thread can call it. Windows keeps its by-PID kill.
- **The `openlogi://quit` command and the GUI's `SUITE_QUITTING` flag are
  gone.** The flag was added (2026-08-26) after the reflex resurrected a quit
  agent mid-teardown; the loss grace `SPAWN_AFTER_LOSS` that landed the next
  day is the structural guard — the reflex waits 2 s after a lost connection —
  and the agent quits the GUI before it drops the socket, so the GUI is gone
  before the reflex may fire. Linux has no GUI quit: it has no tray, and the
  GUI's spawn of a removed binary fails harmlessly.

## 2026-11: `0x1b04` reporting is released at arm, not remembered across runs

The temporary diversion bits a capture session writes (`divert`, `rawXY`,
`forceRawXY`) live in device RAM, survive any process that dies without
restoring them, and cross hosts with a Bluetooth or Bolt device. A leaked
raw-XY diversion is what #917 and #1281 report: a button — or, with raw-XY on
a gesture source, the pointer — dead until the device power-cycles, on any
machine it is paired with. Until now only a session's in-memory
`ArmedReporting` knew what it had written, so every exit that skipped
restore (crash, `kill -9`, an Apple-Event quit the agent never handled,
shutdown while device I/O was suspended) leaked for good: the next session
only ever wrote the controls its own spec listed, so a leak on any other
control — a button the user had since unbound, a control a different
OpenLogi version or another client diverted — was never touched again, and
the host-switch session replayed the leaked bits as the key's "original".

The fix reads the device and asserts the wanted state; it persists nothing:

- **Arming releases the rest of the table, then writes the spec's controls.**
  Every control the spec wants is diverted with a write whatever reporting
  was found — a found diversion is recorded as the pre-arm state and logged,
  never trusted as "already armed". Every other divertable control the device
  lists is read and, if diverted, written to native (`release_change`),
  including controls OpenLogi never models: another client's leftovers, the
  virtual gesture control `0x00d7`. Spec writes stay fatal to arming (rollback
  follows); release writes are best effort — a control the session does not
  capture must not cost it the ones it does. An already-native table costs one
  read per control and no write. The first request the device leaves
  unanswered ends the pass; the next arm tries again.
- **Nothing is diverted until every `0x1b04` read is done.** From the first
  divert until it is armed, a session has no listener for diverted input and
  hears no stop, so a press there is lost and a quit there leaks. The spec's
  controls are therefore read first, the rest of the table is released next,
  and the diverts follow back to back. Before the first divert, a stop ends
  the session at the next read: nothing is diverted yet, and a Flow crossing
  waits for it. A release already on its way lands first, because a keyboard
  session can divert the same key next.
- **What another owner diverts is left alone, by identity.** The release skips
  the host-switch session's keys (`host_channel`) and a diversion the host
  kernel made on that route (`kernel_diverts`). There is no ownership table
  beyond these two checks: while a device has no keyboard session, everything
  else divertable on it is capture's to release. The kernel check sits inside
  `release_change`, so the CLI's reset keeps that diversion too; raw XY left on
  top of it is still cleared.
- **A keyboard is released only while it binds no key.** That covers the ERGO
  K860 reported on #917: an uninstalled Options+ had left 16 of its keys
  diverted, Lock among them, and OpenLogi bound none. A keyboard that binds a
  key in any profile, or hands its G-key row over, has a second `0x1b04`
  session, which diverts and hands back keys in place as apps change. A list
  of those keys in the gesture session's spec went stale while that session
  armed, so a newly bound key could be cleared as a leak, and it restarted the
  gesture session on every app change that altered the list. The agent
  therefore sets `CaptureSpec::release_leaks` only for a device without a
  keyboard session. A leak on another key of a keyboard that has one waits for
  `--reset`.
- **The first binding waits for a release in progress.** It starts the keyboard
  session while the gesture session may still be arming with the release. The
  keyboard session holds `ChannelRegistry::key_ownership` for as long as it
  runs, and waits for it to start. The gesture session only tries to take it,
  and arms without the release when it cannot: waiting could last as long as
  the binding does.
- **A release never writes the remap.** It sends `remap: None`, which the
  device reads as "keep the current remap". The remap read beforehand may be
  older than another client's change, most of all in `--reset`, which reads the
  whole table before its first write.
- **Restore lands on native, never on "original".** The pre-arm snapshot is
  still recorded (a transport failure cannot prove the write was rejected),
  but the restore write clears `divert` and `rawXY` in every session including
  host switch; only the kernel's own diversion is handed back as found.
- **No on-disk record of what was written.** A persisted ledger would be one
  more owner that can go stale (other host, other client, older version); the
  device is the single source of truth, and reading it works for a device that
  arrives already broken.
- **The same write is the recovery tool.** `openlogi diag controls` reads
  every control's reporting back so a leak is seen, not inferred from a dead
  pointer, and `--reset` drives `release_change` over the whole table for a
  device no agent will arm again (uninstalled, other machine). It holds the
  agent's instance lock (`agent::exclude`), because a live session would divert
  its controls again behind the reset. It does not use
  `0x1b04` v6 `resetAllCidReportSettings`: that also drops persistent remaps
  the user set, and only some firmware has it.

`forceRawXY` is cleared wherever it is found set and the control advertises
the capability — in a spec control's divert write as much as in a release;
nothing in OpenLogi ever sets it, so a set bit is always someone else's leak.
Where the control lacks the capability the valid bit is never sent.
Coexisting with Options+ on the same device is not a supported configuration —
capture would release its diversions at arm.

## 2026-11: The virtual HID keyboard reports Apple's vendor ID

The virtual keyboard first set no vendor or product ID, so both read as 0.
Built-in keyboards on the FIFO transport report the same: on a `Mac17,9`
running macOS 27, `Apple Internal Keyboard / Trackpad` has `VendorID` 0 and
`ProductID` 0. Karabiner-Elements identifies a device by these IDs. It gave
both keyboards the identifiers `{"is_keyboard": true}`, listed them as one
device, grabbed both, and applied the built-in keyboard's simple
modifications to OpenLogi's keys. Its re-posted keys also come from
Karabiner's own virtual keyboard, so the hook's product-name check no longer
recognises them as OpenLogi's output. Older built-in keyboards on the SPI
transport report Apple's vendor ID and a product ID, which is why the clash
appears only on some Macs.

- **Vendor ID `0x05AC`, product ID `0x4F4C`.** OpenLogi owns no USB vendor
  ID. Karabiner-Elements' virtual keyboard reports Apple's (`0x05AC`, product
  591), and OpenLogi follows that convention. Logitech's ID would make
  `openlogi-hid` open the device as a HID++ candidate.
- **A product ID no Apple keyboard driver claims.** `AppleHIDKeyboard.kext`
  binds its keyboard drivers to specific Apple product IDs, 591 among them,
  which is why Karabiner chose it. `0x4F4C` ("OL" in ASCII) is in neither the
  USB ID database's Apple list nor any macOS 27 driver personality, so the
  device keeps the generic HID event driver it had without IDs. A unit test
  rejects zero IDs, Logitech's vendor ID and the product IDs those
  personalities list.
- **Apple may ship a product with this ID.** That risk comes with borrowing
  Apple's vendor ID. If it happens, pick another unused ID.
- **With distinct IDs, Karabiner-Elements users can ignore the device.** It
  appears as its own keyboard (`vendor_id` 1452, `product_id` 20300).

## 2026-11: Only Logitech nodes raise hotplug events

The native backend's `watch` used to report every HID node the host added or
removed. Every consumer answers an event by rescanning, and a rescan sends HID++
requests to every Logitech device, so AirPods connecting (about forty Apple
vendor nodes in four seconds) sent requests to an MX Master 3 and an MX
Mechanical over BLE while the radio was busy with that connection. On macOS
26.6 both requests timed out in the kernel within a second of each other, and
from then on `BTLEServer` delivered neither HID++ replies nor input for either
device. Turning Bluetooth off and on did not release it; killing `BTLEServer`
did. The wedge is Apple's, but nothing is gained by touching Logitech devices
because another vendor's device appeared.

- **Filtered at the native backend.** It is the only layer that can still ask
  what an arriving node is (`async_hid::HidBackend::query_devices`). Every
  device OpenLogi drives carries Logitech's vendor id, so the vendor id alone
  decides.
  The trait only allows this (a backend may leave out another vendor's nodes),
  so the scripted and replay backends are unaffected.
- **Removals use the Logitech nodes not yet seen leaving.** A removed node can
  no longer be queried, so the backend keeps the Logitech node ids its
  enumerations and arrivals reported, and drops one only when the hotplug
  stream reads its removal. Not the handle cache: an enumeration replaces
  that, and an inventory pass enumerates more than once, so a removal still
  queued behind a later enumeration would be dropped and the device would stay
  listed until the recovery scan. An id whose removal never comes (an
  enumeration that started before it and finished after) stays in the set; it
  can cost at most one extra rescan, and only on a platform that reuses node
  ids.
- **A failed query still raises an arrival.** Hiding a Logitech arrival would
  leave a device missing until the next recovery scan; one extra rescan for an
  unknown node costs less.
- **Rescans are not narrowed.** A hotplug pass still refreshes every known
  device, so a Logitech node arriving still sends requests to the others.
  Scoping a hotplug pass to the nodes that changed would cover that case too,
  but it reaches into the reconcile core and is left for its own change.

## 2026-11: The agent saves a paired Flow computer in `config.toml`

Until now the agent only read `config.toml`; the GUI and `openlogi api` wrote
it. Flow pairing makes the agent write it, in one place: once both users
confirmed the code, the agent saves the other computer's public key as a
`[[flow.peers]]` entry, then reloads the file as it does after a GUI save.

- **The agent, because the ceremony is the agent's.** `openlogi-flow`'s
  `PairingSession` counts a pairing as complete only after its
  `PeerKeyStore` saved the key, and only then answers the other computer
  `PAIRED`. The GUI is an IPC client that can close at any moment. Sending
  the key to the GUI to save would let a closed window leave the other
  computer trusting this one while this one does not trust it back.
- **The same writer as everyone else.** The store goes through
  `ConfigFile::save`: it checks that the file did not change since it was
  read, holds the lock, and replaces the file atomically. When another writer
  changed the file, it reads it again and adds the peer to the new contents;
  when another writer holds the lock, it waits 20 ms. It gives up after five
  tries and the pairing fails as `SaveFailed`.
- **It only adds.** A new key gets an entry with a unique name and no screen
  edge; the user places the computer in the GUI. A key already saved keeps its
  entry and name and gains the typed address, if any. Nothing is removed or
  renamed.
- **The GUI must read the file again after `Paired`.** A `ConfigFile` it read
  before the pairing is now stale, so its next save reports a conflict, as it
  would after a hand edit.

Pairing runs on an endpoint of its own (port 42425, mDNS service
`_openlogi-pair._udp`) only while the GUI's pairing window keeps it open. It
trusts no key, so it carries nothing but the ceremony; the Flow runtime's
endpoint keeps trusting only the pinned keys.

Verified by loopback tests in which two agent pairing endpoints pair through
real QUIC and save each other in their own config files, and by store tests
that merge into an existing file. No pairing between two real computers has
been run yet.

## 2026-11: Flow is set up in its own window, opened from the device list

Flow is configured in a standalone window, as Settings and Add Device are. A
Flow button in the main window's header, between the view switcher and
Settings, opens it or focuses it. The button's dot repeats the window's
status: green when at least one peer can be reached, amber when something
blocks switching, none when Flow is off or nothing is paired. Its tooltip
and accessible label say the same in words.

The window puts the arrangement first: this computer in the centre, each peer
on the edge `[flow.layout]` maps to it, moved by dragging or with the arrow
keys. Under it, one sentence says which edge reaches which peer and what keeps
the others from working. An inspector edits the selected peer: link state,
edge, and each device's Easy-Switch channel on it. The window edits only this
computer's edges; the way back is set on the peer.

- **Not a Settings page** (as in #1882). Position becomes a "right of this
  computer" select with no picture of the arrangement, and Flow's status
  stays out of sight. Flow is an arrangement users come back to when a
  machine moves or goes offline, not a preference they set once.
- **Not a tab in the main window.** A Devices | Flow tab squeezes the canvas
  into the device list's column and truncates names, and the home page stops
  being the device list. A Flow tab per device (as in #1035) repeats one
  per-computer arrangement on every device.

The cost is a third top-level window. The header button is what makes it
discoverable.

## 2026-10: Backlight writes invalidate other clients' device readings

A successful CLI backlight write could leave the already-open GUI showing the
previous setting: the write's readback went only to its requester, and firmware
does not guarantee a settings broadcast for that write.

The agent uses the existing orchestrator-owned `settings_revision` epoch to
invalidate client readings after a backlight transaction settles. It announces
errors too, because a write may have reached hardware before confirmation failed.
No returned value is broadcast as truth and no configuration file is changed.
An agent-owned task finishes the transaction and publication if its requesting
client disconnects. Admission reserves the existing per-route write order before
task scheduling; hardware execution keeps its existing timeout, excluding queue
wait. The orchestrator lock is never held over hardware I/O.

Desktop invalidates its existing backlight cache rather than joining a read
started before the revision. If a revision arrives while local writes are still
pending, it reads again after their replies settle: a delayed local reply may
predate a newer write from another client. This reconciliation issues no write,
preserves later local intent, and is discarded with the old route's read state.
The notification uses the existing snapshot contract, not a new wire field or
polling timer.

## 2026-10: Channel files are composed from per-release records

Beta releases share the update host with stable ones. A beta publish must
change what `beta` offers and leave what `stable` offers as it is. A stable
hotfix published after a newer beta must not take that beta off the beta
channel. So each release uploads an immutable feed record to
`releases/<tag>/feed/`: its own `latest.json` and one single-item appcast per
architecture. Every publish then composes all channel files again from all
records (`cargo xtask release channels`).

- **Composed again, not edited in place.** Reading the current channel file,
  adding an item and writing it back would make each file depend on the order
  in which tags published. A failed publish would leave it wrong until someone
  repaired it by hand. Composing from the records gives the same files in any
  order.
- **Newest by build version, not by tag version.** A beta's build version is
  the stable release it was cut from, plus its beta number, so build order
  follows the commits. Sparkle and Windows Installer compare build versions.
  The built-in update engine compares release versions, and never offers a
  lower one. The two orders disagree whenever a beta is numbered past a
  release cut after it, which happens when the release PR's version goes
  down in between. The later release can be stable (`0.9.0-beta.5`, then
  `0.8.19`) or another beta (`0.9.0-beta.3`, then `0.8.19-beta.10`). The
  channels offer the release cut last, which has the earlier one's changes.
  Sparkle moves a Mac to it; the built-in engine keeps the higher-numbered
  beta until a release numbered past it. We accept this: `release channels`
  warns whenever a beta is numbered past what the beta channel offers, so
  that a release numbered past the beta can follow.
- **Items copied byte for byte.** The composer never signs. The EdDSA
  signatures stay the ones `release appcast` made, and the private key stays
  in that one step.
- **One appcast per architecture for both channels.** This is Sparkle's own
  channel model: the beta item carries
  `<sparkle:channel>beta</sparkle:channel>`, and Sparkle offers it only to an
  app that allows the beta channel.
- **The bucket lists the releases, not GitHub Releases.** The updater can offer
  only what is on R2, and reading R2 needs no GitHub token. Releases up to
  `v0.8.17` have no record. Until a stable release has one, the current stable
  channel files stand in for it; after that they are not read.
- **A record counts once its manifest is up.** A record's appcasts upload
  first and its `latest.json` last. A record directory without `latest.json`
  is an upload that stopped part way, and the composer skips it, so it cannot
  block later releases. A record with its manifest but a file missing or
  wrong is an error.

## 2026-10: The mock agent's console drives the agent's own indicator state

`openlogi-agent-mock` reads one command per stdin line while the GUI and
overlay stay connected. A developer can then see a low battery, an offline or
failing device, a lock-key or backlight indicator, or an agent restart with no
hardware. Logi Options+ 2.8 has comparable hooks in its agent: a simulated
device on its HID write path and a fake battery feature. OpenLogi puts the
same kind of control in its separate mock binary, so the agent ships none.

- **The agent's state machines, not copies.** A battery reading goes through
  `LowBatteryWatch::take_reading`, a lock key through
  `LockKeyIndicator::announce`, and a backlight level through
  `BacklightOverlayManager`. The orchestrator uses the same calls, so the
  user's settings, the once-per-discharge rule, and the 1.5-second lifetime
  behave as they do in the agent. `take_reading` and `announce` replace the
  separate public calls that the orchestrator used to sequence by itself, so
  no caller can skip the settings check.
- **Words for people, values for tests.** Tests build `Command` values and
  call `MockAgent::apply` with explicit `AppSettings`. No test reads a config
  file or depends on the command words.
- **A thread of its own for stdin.** Tokio's `stdin` reads on the blocking
  pool and cannot cancel the read, so it can hold up runtime shutdown. A std
  thread reads the lines and one task applies them in order. When stdin
  closes, the console stops and the mock keeps serving.
- **Semantic state only.** The console changes what the IPC contract already
  exposes. It does not model HID channels, reports, or barriers. Those stay
  the Phase 4 replay scenarios in
  [MOCK_DEVICE_TESTING.md](MOCK_DEVICE_TESTING.md#phase-4-lifecycle-and-fault-scenarios).
- **`disconnect` closes connections, not the process.** Each connection
  waits on a shared signal beside its requests. The overlay's agent-lost path
  and the GUI's reconnect can then be tried without losing the mock's state.

Verified with unit tests of every command and an in-memory connection that
`disconnect` closes, and by piping commands into the built binary on macOS.
Nobody has watched the GUI or the overlay follow the console yet.

## 2026-10: An animated desktop switch types the user's Space shortcut first

0.8.16 shipped the timed DockSwipe slide of the next entry. Users on macOS
26.6.1 and 27.0.1 report that it is slower than a native Ctrl+←/→ switch
(#1722) and that it stutters in the middle (#1972). The Dock plays its own
slide for that shortcut. An animated switch therefore types the user's "Move
left a space" or "Move right a space" shortcut (symbolic hotkeys 79 and 81),
as #1847 proposed. This revisits the "Not the shortcut" point below.

- **Typed as a keyboard types it.** Each modifier goes down as a key of its
  own, and an arrow key carries the numeric-pad flag. WindowServer ignores a
  synthesized hotkey in any other shape (#1653).
- **Through the virtual HID keyboard when it is installed.** Each edge goes
  through the device, as a held chord's edges do. An edge the device does not
  carry goes out as its `CGEvent`. Every `CGEvent` is built before the first
  edge goes out.
- **Held chords stay intact.** The keystroke is typed under the held-chord
  lock. A held modifier the shortcut does not use is lifted for the keystroke
  and pressed again after it. A held modifier the shortcut uses stays down.
- **The slide stays as the fallback.** Its frames are built before the gate.
  They are posted when the shortcut is off or cannot be read, and when a held
  chord holds the shortcut's key down. A rebound shortcut is read from its
  record, so it still switches with the Dock's slide.
- **Instant stays a DockSwipe.** With `animate_desktop_switch` off, the switch
  posts the two-frame DockSwipe, because the shortcut always animates.

Verified: unit tests check the order, flags and routing key of every edge.
#1847's author switched both ways with the Dock's slide on macOS 27.0.1. That
run used the `CGEvent` edges, because the test process had no virtual
keyboard. On 0.8.16, #1653's reporter switched Spaces with the slide through
a Ctrl+←/→ binding on the virtual keyboard. That binding sends the same four
reports as this keystroke. Not verified on hardware: this keystroke through
the virtual keyboard, and the fallback slide.

## 2026-10: Desktop switches slide like an Options+ three-finger swipe, and can switch at once

Previous Desktop and Next Desktop on macOS posted a DockSwipe of two frames,
Began and Ended, so the Dock changed Space with no slide (#1673). Two pull
requests proposed a slide. #1847 posts the user's "Move left a space" and
"Move right a space" shortcuts (symbolic hotkeys 79 and 81) and falls back to
the DockSwipe when they are off. #1672 posts DockSwipe frames that follow a
live drag. OpenLogi posts timed DockSwipe frames, as Logi Options+ does for
its three-finger swipe, and keeps the two-frame switch as an option.

- **The Options+ timing.** Logi Options+ 2.8 posts one DockSwipe frame per
  tick of a 16.6 ms timer (`injectionPeriodInMs` in
  `gesture_handler_3_finger_horz_swipe`), and each tick consumes 15% of the
  motion still pending. OpenLogi has no hand to follow, so it starts with one
  desktop width pending. It posts 19 moving frames, 16.6 ms apart, until less
  than 5% remains (progress 0.954). An Ended frame with an exit velocity then
  lets the Dock finish. The progress is past the Options+ completion threshold
  (0.3), so the Dock completes the switch. These values come from static
  analysis of the Options+ binary, not from a trace of its events.
- **Not the shortcut.** Options+ also has a Ctrl+Arrow keystroke for a
  one-shot move (`+[injector InjectMoveToLeftSpace]`), which is close to
  #1847. The static analysis did not find which actions call it. The shortcut
  can be off or rebound, and then #1847 switches with no slide again. The
  DockSwipe needs no user setting, and the Space confirmation per display
  stays as it is.
- **Frame fields from #1672.** Up to macOS 26 a slide frame carries the
  fields #1672 found, with the progress in field 124. macOS 27 reads an
  attached `IOHIDEvent` instead (#1703). There each frame carries the same
  progress in its DockSwipe progress field, and the Ended frame adds the
  velocity child, as Mac Mouse Fix posts its swipes on macOS 27. One
  `LazyLock` owns the choice of layout, and an ast-grep rule keeps it the
  only one.
- **On by default, with an off switch.** `animate_desktop_switch` is on,
  because the Options+ swipe animates. Off restores the two-frame switch for
  users who prefer no slide. Only macOS reads it, and the settings page shows
  it only on macOS.
- **The action waits for the slide to be posted.** The action worker posts
  every frame before it takes the next action, about 315 ms, so two switches
  in a row do not mix their frames. A switch that starts while another is
  under way is skipped, as before.

Verified on macOS 26.7 with a screen recording: the slide shows about eight
intermediate frames at 30 fps, and the two-frame switch jumps in one frame.
The macOS 27 slide is verified only as event construction in unit tests;
nobody has run it on macOS 27 yet.

## 2026-10: macOS key synthesis types through a virtual HID keyboard when entitled

A key that `CGEventPost` injects enters the window server as software input.
Some system consumers treat it differently from a key typed on a keyboard:
issues #1653 and #744 report shortcuts that a real keyboard triggers and a
posted event does not. An `IOHIDUserDevice` keyboard reports its keys into the
HID event system, where a USB keyboard's keys enter. The agent therefore
creates one at arming and sends shortcut keys through it.

- **The entitlement decides, at run time.** Creating the device needs the
  restricted `com.apple.developer.hid.virtual.device` entitlement. Apple grants
  it only through a provisioning profile, and AMFI kills a process that claims
  it without one (an ad-hoc signed probe exited with `SIGKILL` on macOS 26.7).
  Release builds embed a Developer ID profile for `org.openlogi.agent` that
  grants it. Local and dev builds carry none, so there creation fails and
  every key stays on `CGEventPost`.
- **The claim and its profile ship together, or neither does.**
  `xtask/src/commands/macos/bundle/provisioning.rs` embeds the profile and
  writes the agent's entitlements from it, so no entitlements file can claim
  the grant alone. Before the build starts, it rejects a profile that would get
  the agent killed on a user's Mac: one limited to registered devices, one for
  another App ID, one without the grant, or an expired one. After signing, it
  checks that the profile includes the signing certificate. The release
  workflow requires the profile, so a signed release cannot fall back to
  `CGEventPost` without anyone noticing.
- **Logi Options+ creates the same kind of device, but sends nothing through
  it.** Its 2.8.981479 agent holds the entitlement and a Developer ID profile.
  `gestures::create_virtual_hid_keyboard` passes only a `ReportDescriptor` (a
  65-byte boot keyboard with five key slots and an LED output report). The
  binary imports no `IOHIDUserDeviceHandleReport*` function, and the gesture
  then posts F14 or F15 as `CGEvent`s. OpenLogi's use of input reports has no
  Options+ precedent to copy.
- **A boot keyboard without outputs.** The descriptor has the modifier bitmap,
  a reserved byte and six key slots: an eight-byte input report without a
  report ID. It declares no LED report, because a device without a dispatch
  queue receives no output reports. The properties set the descriptor,
  `Product`, and since 2026-11 a vendor and product ID (see "The virtual HID
  keyboard reports Apple's vendor ID"). The vendor ID is not Logitech's, so
  `openlogi-hid`'s Logitech filter never opens the device.
- **A key is released on the path that pressed it.** A key without a HID usage,
  a press beyond six keys, and an up edge whose down edge the device did not
  carry all go out as `CGEvent`s. A tap reports its release before it returns,
  so the device holds keys only for held chords. A rejected report removes the
  device and reports every key released; key synthesis then posts `CGEvent`s
  for the rest of the process. The keys that held chords still own go down
  again as `CGEvent`s, so each chord's release finds its keys down.
- **The hook recognises the device by name.** Its key events carry no
  `SYNTHETIC_EVENT_USER_DATA`, because the HID event system creates them. The
  hook resolves each key event's sender to the device's `Product` and skips
  OpenLogi's own, as it skips a tagged `CGEvent`.
- **The agent owns it.** Only the armed agent creates the device. The exit path
  removes it after the input workers stop, so a chord released during shutdown
  still reaches it. The CLI and the GUI keep posting `CGEvent`s.

Verified with unit tests of the report state, the routing and the descriptor,
and by running an unentitled build: creation fails and keys keep the
`CGEvent` path. Nobody has run an entitled build, so the report path and its
effect on #1653 and #744 are not verified.

## 2026-10: One application on every platform is an `[apps]` alias

A per-app profile was keyed by the identifier one platform reports: a macOS
bundle id, a Linux application id, or a Windows executable path. The same
application has a different identifier on each platform, so a profile written
on one did not apply on another. Logi Options+ 2.8 solves this with one
`applicationId` and a list of detection rules per platform
(`applications.json`). OpenLogi adds the same layer as a table in
`config.toml`, and accepts the config format change (schema 9).

- **A separate table, referenced by key.** `[apps.<alias>]` lists the
  identifiers of one application per platform. A profile references it as
  `app:<alias>`, the same way the existing `exe:<filename>` key names an
  executable. Profiles keyed by a platform identifier keep working unchanged,
  so no existing file needs to move. Later features that select an
  application, such as scene templates, can take the same `app:` key.
- **The most specific key wins.** The matcher tries the exact identifier, then
  `exe:<filename>`, then the alias that lists the exact identifier, then the
  alias that lists `exe:<filename>`. A profile keyed by the platform's own
  identifier therefore wins over an alias profile. That lets one platform
  differ from a shared profile.
- **One alias per identifier.** Two aliases that list the same identifier for
  one platform stop the load, because the matcher could not choose between
  them. An identifier can repeat across platforms.
- **An undefined alias stops the load.** A misspelled `app:` key would match
  nothing and silently do nothing, so loading rejects it, as the strict schema
  rejects other mistakes. Windows identifiers must be lower-case for the same
  reason: Windows reports lower-case paths.
- **One matcher.** `openlogi_core::app` owns both the `exe:` fallback and the
  alias lookup for button profiles and Actions Ring layouts, and an ast-grep
  rule keeps a second copy out.
- **The desktop app reads aliases but does not write them yet.** It shows an
  alias profile under the alias name and stops offering an application that
  already runs under a profile. Sharing a profile across platforms from the
  GUI, and a hint for an alias with no identifier on this platform, need new
  strings in every locale. A later change adds them.

Verified with unit tests, which CI runs on macOS, Linux, and Windows. Nobody
has used one config on two platforms with a real application yet.

## 2026-10: On Wayland, the ring opens a layer-shell surface on each display

A Wayland client cannot read the global cursor position or place its own
windows. Since #1004 the overlay has opened one ring window per display, and
each window draws the ring where the pointer enters it. On GNOME 50 with two
monitors, both rings appeared on one monitor (#1901). An ordinary window
cannot name its output, Mutter put both windows on one display, and each
window that heard the pointer drew a ring of its own.

- **Layer-shell surfaces first.** A `wlr-layer-shell` surface names its
  output. Each display gets one on the overlay layer, anchored to all four
  edges and without keyboard focus. The surface has no size of its own, so
  the compositor sizes it to the display. GPUI derives display bounds from an
  integer scale, which is wrong under fractional scaling, so the overlay does
  not use them here.
- **Ordinary windows as the fallback.** GNOME does not offer
  `wlr-layer-shell`, so there the overlay opens the maximized windows it
  opened before. The overlay remembers the first refusal for the life of the
  process, for rings and notices alike. GPUI binds the compositor's globals
  once, and each refused request leaves behind the `wl_surface` GPUI created
  for it.
- **One window draws the ring.** The windows of one ring share one record of
  which window heard the pointer last, and only that window draws the ring.
  When the windows are stacked on one display, the last to hear the pointer
  is the one on top, the only one a click can reach. A window that loses the
  ring also drops its hovered slot.
- **GNOME needs the companion extension for ring shortcuts.** On GNOME the
  fallback ring is an ordinary window, so Mutter gives it keyboard focus when
  it maps ([#1826](https://github.com/AprilNEA/OpenLogi/issues/1826)). The
  ring itself needs only the pointer, but a slot shortcut (Copy, Paste, Back,
  ...) goes to the focused window. Without help those shortcuts reach the ring
  instead of the application. The
  [`openlogi-frontmost@openlogi.dev`](../../crates/openlogi-hook/gnome-shell-extension/README.md)
  extension hands keyboard focus back to the window that was focused before
  the ring. `MetaWindow.focus()` does not raise, so the ring stays on top and
  keeps pointer input. The same extension publishes focused-window WM_CLASS for
  per-app profiles and skips GNOME's opening animation for ring windows
  ([#1210](https://github.com/AprilNEA/OpenLogi/issues/1210)). Install it from
  the extension README; with the extension disabled, GNOME ring shortcuts and
  per-app switching on native Wayland apps do not work.

Verified with unit tests and a GPUI test that opens two ring windows for one
ring. Node.js regression tests cover the extension's focus hand-back. Nobody
has run the Wayland paths on screen yet. CI builds and tests them on Linux.

## 2026-10: The lock-key indicator follows Logi Options+ 2.8, without Fn Lock

Logi Options+ 2.8 shows lock-key changes in its own on-screen indicator. Its
`0x4220` handler compares each broadcast bitmask with the last one and posts
one indicator per changed bit. Its `osd_resources.json` shows Caps Lock on
every platform and Num Lock and Scroll Lock on Windows only. OpenLogi follows
both rules.

- **A baseline before the first change.** The agent reads the keyboard's lock
  state (`GetLockState`) when it learns the device, and announces only bits
  that change after that. Num Lock is usually on under Windows, so a keyboard
  that connects must not announce it. A keyboard that goes offline, or that
  reconnects between two scans, loses its baseline and is read again. Options+
  probably reads a baseline at start too; that part of the disassembly is not
  verified.
- **The agent sees every change; the indicator shows the latest.** The device
  layer hands changes to the agent in a small queue, not a latest-value cell,
  so a change the platform rule drops (Num Lock on macOS) cannot hide one it
  keeps (Caps Lock) reported with it. The indicator shows only the latest
  change, so presses in quick succession can skip the states between them.
- **The agent owns the indicator.** It shows a change for 1.5 seconds, the
  backlight indicator's time, and a newer change replaces it. The overlay
  hides the indicator when the connection to the agent drops, as it does for
  notices.
- **On by default.** One global switch, `lock_key_notifications`, turns it
  off. The Options+ default for its setting was not found in the static
  analysis.
- **No Fn Lock yet.** Options+ also shows "Media Keys" and "F-Keys". OpenLogi
  writes the Fn Lock state back to a keyboard when it reconnects, and the
  keyboard reports that write like a key press, so the indicator would show
  on every reconnect. That needs its own decision.

Verified with unit tests. Nobody has seen the indicator on screen with a real
keyboard yet.

## 2026-10: Low-battery notices are drawn by the overlay, not sent as OS notifications

Logi Options+ 2.8 shows a low battery in its own on-screen toast
(`logi::overlay::battery_notification`, the `low_battery` entry of its
`notification_resources.json`), on by default. It sends OS notifications only
for macros and integrations. OpenLogi follows the same split.

- **No notification permission.** An OS notification needs authorization on
  macOS, a registered app identity on Windows, and a notification daemon on
  Linux. The overlay runs whenever the agent is armed, with or without the
  settings app, and already places windows per display.
- **One rule for low.** `BatteryInfo::needs_attention` in `openlogi-core`
  decides it for the agent's notice and the settings app's battery colour, and
  an ast-grep rule keeps a second copy out.
- **The agent owns a notice.** It decides when to post one and when it ends
  (8 seconds), so an overlay that starts or reconnects sees only the notices
  that are current. Notices travel in their own observation cell
  (`observe_notices`), not in the agent snapshot, so a notice does not wake
  every state observer. When the connection to the agent drops, the overlay
  clears the cards at once, because nothing else would ever end them. The
  backlight indicator follows the same rule.
- **Once per discharge.** A device is announced when it becomes low, and
  again only after it charges or reads 30% or more, so a reading that wobbles
  around 20% does not repeat the notice.
- **Not click-through.** The card sits at the bottom centre of the usable area
  of the display under the cursor (macOS visible frame, Windows work area,
  Wayland layer-shell surface anchored to the bottom edge, X11 display). It
  opens without taking focus, and a click closes it.

Verified with unit tests, and on screen on macOS against the mock agent's
demo: the card appears at the bottom centre above the Dock and closes after 8
seconds. A click to close is covered by unit tests only. The Windows and Linux
windows are checked only by CI builds; nobody has seen them on screen yet.

## 2026-10: Litra is reached over HID++ `0x1990`, with the raw report as fallback

The "raw" Litra report `[0x11, 0xff, 0x04, …]` was always a HID++ 2.0 long
report: device `0xff`, feature index 4, the `0x1990 Illumination` setters.
Hard-coding the index sent writes to the wrong feature on any firmware that
lists `0x1990` elsewhere, and nothing was ever read back. Logi Options+ 2.8
resolves the index through the root feature, reads the light's ranges and
state, and writes a value only when it differs from the one it read.

- **HID++ first.** A command opens the light's own node as HID++, pings it,
  looks `0x1990` up through the root feature and reads the light's ranges and
  state. It writes only a changed value, reads the written control back, and
  checks values against the ranges the light reports rather than the static
  per-model ones.
- **The effective maximum is gated.** `getBrightnessEffectiveMax` is read only
  for feature version 1 with the dynamic-maximum flag set, as the
  specification and Options+ gate it.
- **The raw report stays as the fallback.** It is the path every earlier
  release shipped and the only one proven on hardware. A light that opens but
  does not answer the ping, list `0x1990` or have its state read within one
  second gets it instead; without the deadline it would hold the command for
  the channel's five-second request timeout. That answer is remembered per
  route and OS node for the life of the process, so a light that comes back as
  a different OS node is asked again. A refused open says nothing about the
  light, so it falls back for that command only.
- **No raw retry after a HID++ write.** Once the command has gone out over
  HID++, a failure is returned rather than repeated as a raw report.
- **One link per light.** The agent keeps the light's HID++ channel open and
  listens on it, so commands and notifications share one channel and the
  feature lookup runs once. A channel that stops answering is replaced on the
  next command, and the listener follows the new one.
- **A change on the light is the new setting.** Options+ broadcasts the state
  a `0x1990` notification reports and stores it as the light's settings. The
  agent keeps a value changed with the light's buttons or by another program
  in place of the saved one, so a reconnect writes it back instead of undoing
  it, and publishes it so the settings app can save it. A save of that control
  or a write from OpenLogi replaces it; the power of a camera-linked light is
  a manual choice until the next camera transition instead. The desktop app
  saves each published change, except on a light with one of its own writes in
  flight. The agent takes the controls a write sets before it writes and gives
  them back only if the write fails, so a state published during the write
  never offers the old change, and the app cannot save it over the value the
  user just chose. The agent holds what a write took until the write settles,
  so a reload during the write replaces it as it replaces any change, and a
  failed write gives back only what is left. The app reloads its own saves
  with `reload_saved_config`.
  It writes each control it changes before it saves it, and the write takes
  the change, so a saved value that differs from the one before is the app's
  copy of an earlier report. That save leaves a newer change on the light in
  place, so a press that reaches the agent after the app saved the previous
  one is not written over. The save names the controls the user set without a
  write, as on an offline light (`ChosenLight`): those, and the values the
  save removed, replace the change. The save also names the revision of the
  file it wrote (`ConfigRevision`, a digest of the text). A file the agent
  reads at another revision was edited after the save, so it loads as a plain
  reload. A plain `reload_config`, after a hand edit of `config.toml`, a CLI
  edit or at startup, replaces the change wherever the saved value differs,
  even when it matches an earlier report.
- **OpenLogi's own writes are not changes on the light.** The light echoes
  every setter as a notification. A notification that matches the value the
  agent just wrote is the echo. A brightness the light's effective maximum
  explains is the light's limit, not the user's choice, even when another
  notification is read first: lowered to a limit below the old brightness or
  the old limit, or raised from the limit it sat at once that limit rose. A
  press read together with a limit it stays under is still the user's. Nor is
  a brightness a request was clamped to: the light sends the clamp when a
  request asks for more than the limit, and holds the limit, which nobody
  chose. A clamp the light's button made still follows a press on it. A clamp
  stops explaining the brightness once the button makes a clamp, or once a
  later brightness differs from the clamped one. A notification that arrives
  while the light is read makes the watcher read it again, at most three times
  per notification; a light that keeps notifying is read again on the next
  call without waiting. The published state still follows the write: the
  watcher reports the state a write read back once, whether or not the light
  echoes it, unless a later read replaced it.

Verified against scripted lights only; the repository has no Litra capture yet.

## 2026-10: RGB software control is held per session and handed back on exit

A volatile `0x8071` effect shows only while the host holds software control,
so a successful write keeps it. The agent used to keep it forever, which left
a keyboard frozen on the last colour after OpenLogi quit, with no other host
able to take it until a power cycle.

- **Hand it back on a final exit.** Tray quit, uninstall, and SIGTERM return
  cluster control to the firmware before the HID++ fleet stops, so lighting
  goes back to the onboard effect. G HUB behaves this way, and Solaar's RGB
  control restores firmware control on close to match it. It is also the rule
  this agent already follows for diversion: leave the device in its native
  state. Logi Options+ is no reference here: it builds the `0x8070`/`0x8071`
  wrappers but never drives them, and claims only `0x1300` for the
  precision-mode DPI LED.
- **Not on a handover or replacement.** The successor repaints on arrival, so
  releasing would only flash the onboard effect, and the successor's own
  final exit still hands control back. A disconnect or crash cannot send
  anything; the firmware drops volatile state on power loss.
- **Clear the two claimed bits, keep the rest.** The release clears
  `ALL_CLUSTERS` and `POWER_MODES`, also when it found them set, and keeps the
  other control and event flags from before the session's first claim.
  Restoring that snapshot verbatim would leave control held forever after an
  agent that never released it, which every earlier build was.
- **The agent also claims power modes, and wakes the lights.** Its claim
  writes the found control flags plus `ALL_CLUSTERS | POWER_MODES`, and the
  found event flags plus `USER_ACTIVITY | NO_USER_ACTIVITY_TIMEOUT` (`0x03`
  and `0x06` on a keyboard nothing else holds). The firmware still dims and
  turns off the lights after its idle timeouts, but with power modes held a
  G915 TKL stays dark until the host wakes it. So each lease runs a listener:
  on the first user-activity event after the idle event, it sends full power
  and writes the configured lighting again. Solaar differs in three ways: it
  switches the event byte by state (`01 03 04` active, `01 03 02` idle), runs
  its own sleep timer and dim ramp, and releases with `01 00 00`. Here the
  firmware does the sleep part, and the release keeps the event flags.
- **A new listener assumes the keyboard is idle.** The first user activity it
  sees is a wake. The idle event can come between the claim and the
  subscription. The keyboard can also be idle before the claim, and nothing
  says that it repeats the event for a new claim. Subscribing before the
  claim would cover only the first case. The cost is one extra wake when the
  keyboard was not idle.
- **A failed wake leaves the keyboard idle.** When full power does not go out,
  for example because another lighting write holds the route past the budget of
  the wake, the listener goes back to idle. The next user-activity event tries
  again, with no idle event in between.
- **Full power set elsewhere after a wake repeats the paint.** On Windows,
  Logitech's LampArray service (`logi_lamparray_service`) writes the power
  mode when the keyboard wakes, and again about 4 s later. The agent sees each
  write as a `setRgbPowerMode` response it did not ask for (software id
  `0xf`). A PRO X TKL LIGHTSPEED on its cable then shows its onboard effect.
  With the service stopped, neither that keyboard nor a G915 TKL sent such a
  response on a wake, and the colour stayed. The service starts with Windows,
  so the agent has to work beside it. The listener treats that response as a
  request to write the lighting again, without another full-power write. It
  does so at most four times per wake and not after the next idle event, so a
  client that answers each paint with full power cannot keep the agent
  painting. A timer would have to guess the 4 s.
  The response does not say which mode was set: its payload is `01 00`, and a
  G915 TKL answers the agent's own full-power write the same way. So an
  unknown mode repeats the paint too.
- **A repaint reads its colour under the route lock.** A colour change or a
  disable sets the desired lighting before its own write queues. A wake or a
  repaint that waited for the lock therefore acts on the newest choice, and
  writes nothing to a device that was disabled in the meantime.
- **The standalone CLI keeps the colour, not power control.** Leaving a
  colour set is the point of `openlogi diag lighting`, so only the agent's
  exit consumes the leases. Its claim takes `ALL_CLUSTERS` and keeps the found
  flags otherwise: with no listener after the command exits, nothing could
  wake the lights.
- **An agent that stops without a release leaves both bits set.** A kill
  leaves `0x8071` function 5 reading `03 06`. A later agent from this build
  clears both control bits on its own exit, and the events stay at `06`. When
  its listener cannot open, it clears only the power-mode bit.
  0.9.0 keeps the flags it finds, holds `POWER_MODES` with no listener, and
  can leave a G915 TKL dark after idle.
- **A disabled keyboard gets no wake.** Disabled devices get no hardware
  writes, so the listener parks and sends nothing. A keyboard disabled while
  the agent holds its lighting can stay dark after idle. A key press ignored
  while it was disabled ends the idle state, so after it is enabled again the
  lights can stay dark until the next idle timeout and key press.
- **Lighting off is not a release.** It writes black under the same control;
  releasing there would light the onboard effect instead.
- **The exit waits for writes already running.** It refuses new lighting
  writes first, then gives running ones a bounded wait to record their
  leases, so a first write that claims while the agent quits is still handed
  back. A write still running at the deadline keeps its control, and the
  exit logs it.
- **A lease belongs to one device.** It is bound to the connection the claim
  went through and released only through that connection while inventory
  still publishes it, which covers a replug. A receiver slot keeps the
  receiver's connection when another device is paired into it, so every
  write also records the unit ID the device reports (`0x0003`), including
  one that finds control already held: the replacement may be held by this
  session's earlier claim or by another host. A write with another unit ID
  replaces the lease, and the release re-reads the unit ID and leaves a
  different device alone. Inventory snapshots do not void leases: they trail
  the channel a write goes through, so dropping a route's lease when a
  snapshot shows its device gone could erase a claim already taken on the
  replacement. A device without `0x0003` is identified by having none.
- **`0x8081` per-key frames go under the same claim.** While the firmware
  owns a cluster it draws its own effect over host frames. On a device with an
  `0x8071` engine a per-key write therefore claims (with rollback), sets
  Static as the base on every cluster that offers it, paints, and replays the
  first frame after a fresh claim, as Solaar does. A device with only `0x8081`
  has no engine to take over and is written as before.

Verified against scripted devices only; the repository has no `0x8071` or
`0x8081` capture yet.

## 2026-10: macOS updates go through Sparkle, which never polls

The built-in engine replaces the running bundle in place, so a standard user
whose copy sits in an `/Applications` they cannot write to gets a permission
error instead of an update, and there is no install on quit. Sparkle asks for
administrator rights there and installs on quit. The signed macOS bundle now
embeds Sparkle 2 (through `gpui-updater-sparkle`, loaded at run time) and the
engine stays the fallback everywhere else.

- **The privacy promise outranks Sparkle's defaults.** Updates are opt-in and
  OpenLogi does not poll. The bundle ships `SUEnableAutomaticChecks = NO` and
  the app switches the schedule off should the user defaults turn it on; the
  one launch check is OpenLogi's own, behind **Check for updates**, and opens
  no window. `SUAllowsAutomaticUpdates = YES` is what lets **Automatic updates**
  work without the schedule: Sparkle's settings otherwise tie automatic
  downloads to automatic checks (`SPUUpdaterSettings.m`). The config owns the
  preference and Sparkle's `automaticallyDownloadsUpdates` mirrors it; a change
  made with the checkbox in Sparkle's update window is adopted back.
- **One feed per architecture, not a universal build.** The release ships an
  arm64 and an x86_64 DMG from a build matrix; `SUFeedURL` points each bundle
  at `appcast-<arch>.xml`, which keeps the matrix and the DMGs as they are. A
  universal bundle would allow one feed but doubles every binary in the
  download and changes what the release builds.
- **Signed on Linux, in Rust.** `release appcast` signs in the publish job
  through `gpui-updater-release`, checked against signatures Sparkle's own
  `sign_update` made, instead of running Sparkle's macOS-only tools there. It
  refuses a private key that does not match the public key the bundles embed.
- **Deltas from the three newest Sparkle releases, made on macOS.** Sparkle
  offers a delta only to an app at exactly its base version, so three bases
  cover most installs and keep the macOS leg's time bounded; everyone else
  takes the full DMG. `BinaryDelta` is macOS-only, so the build leg makes the
  deltas from the stapled DMG and the Linux publish job only signs and lists
  them. A delta is kept only after it rebuilds the new app exactly, and one
  that cannot be made never blocks the release. For 0.8.14 → 0.8.15 on arm64
  the delta is 3.7 MB against a 21.2 MB DMG.
- **`CFBundleVersion` is the crate version.** Sparkle compares the appcast's
  `sparkle:version` against it, and cargo-bundle writes the build's UTC
  timestamp there, which would rank above every release. xtask stamps the
  crate version, as it already did for the helpers, and refuses a Sparkle
  bundle without it. Bundles from before Sparkle keep their timestamps, but
  they update through the engine, which compares the version compiled into
  the binary.
- **Kept: `latest.json` and the DMG minisigs.** Bundles from before Sparkle read
  only the manifest, and they reach a Sparkle bundle through it.
- **Rejected: Sparkle's XPC services.** OpenLogi is not sandboxed, so they never
  run; xtask removes them rather than sign and ship them.

## 2026-09: Grant probes run on notification, with a heartbeat backstop

The hook re-checked the Accessibility grant between every 500 ms run-loop
slice — `AXIsProcessTrusted` plus a throwaway `CGEventTapCreate` — and the
agent polled both privacy grants every 1.2 s for the GUI. Each probe is a
WindowServer round trip that takes seconds around a sleep transition, which is
where the probe-budget work (#952, #1282) came from. macOS posts two
undocumented notifications when the list is edited, and the
[`axwatch`](https://crates.io/crates/axwatch) crate observes both. Measured
against tccd's event log on macOS 26: adding a row, switching it off and
switching it on post both; removing the row posts only the Darwin one.

- **Probe on cue.** `grant::ProbeCue` raises a flag from the watch's handler,
  and the tap thread probes only on a raised flag; the two agent-core grant
  watchers read on the same wakes. Detection latency for an announced edit is
  unchanged (one slice); an unannounced one is bounded by the heartbeat.
- **Keep the heartbeat and the probe.** The notifications are undocumented, and
  a missing run loop, a code-signing rule or a future macOS can swallow them;
  the reconciled probe remains the authority, at 5 s instead of 500 ms. A watch
  that cannot start falls back to the old cadence with a warning, never
  silently.
- **Rejected: `AXIsProcessTrusted` alone on wake.** It stays `true` after the
  row is removed — the very edit only the Darwin notification announces — so
  the read cannot replace the probe.
- **Not changed: `TAP_PROBE_BUDGET`.** Rarer probes make a collision with a
  sleep transition rarer, not impossible; shrinking the budget waits for a
  measured revoke→teardown on hardware.

## 2026-09: A crash respawn re-arms by login session, not by exit code

With `launch_at_login` off, the macOS dormancy gate read every launchd start as
a login the user opted out of, and left 60 s later with the `exit(0)` launchd
never respawns. A crash respawn takes the same path — the plist has one trigger
(`SuccessfulExit` implies `RunAtLoad`) — so one hook-watchdog `exit(78)` on a
lid close silently ended remapping until the user opened the GUI (#952).

- **The gate asks the session, not launchd.** Arming records the login session
  (kernel boot session UUID + audit session id) in the runtime dir; every final
  `exit(0)` — tray Quit, uninstall, SIGTERM — erases it; a handover to a
  scheduled successor (binary update, Input Monitoring relaunch) keeps it. A
  start that finds its own session recorded re-arms at once; a login finds a
  stale session and stays dormant. The boot half is required: audit ids repeat
  across boots.
- **Rejected: a second, crash-only plist** (`KeepAlive = {Crashed: true}`, no
  `RunAtLoad`). `Crashed` does not cover `exit(78)` or a panic's `exit(101)`,
  which are exactly the exits that need recovery, and it would reintroduce the
  two-label registration the 2026-08 lifecycle work removed.
- **SIGTERM is final.** launchd's logout and dev tooling mean "stop". The
  stale-agent takeover (`takeover.rs`) sends it too, and there the successor
  would rather find the record; it makes no difference, because the only
  starts that reach the takeover are GUI kickstarts, and that GUI's
  declaration arms the successor anyway.

## 2026-09: The macOS device-I/O gate follows powerd, through an SPI, and fails open

The gate that keeps HID access off while the Mac is dark (#656) was first built
on `NSWorkspace` notifications (#1142): `WillSleep` / `ScreensDidSleep` /
`SessionDidResignActive` closed it, `ScreensDidWake` / `SessionDidBecomeActive`
reopened it. Those are edges, and macOS does not guarantee the wake edge —
Apple DTS (developer forums thread 796109) confirms `ScreensDidWake` is skipped
on some MacBooks for a lid-close/open cycle and that the system may not even
run the app's run loop to deliver it. One dropped edge paused device I/O until
the agent was restarted (#1281). The screen-sleep source was never a
requirement in its own right: it stood in for "not a DarkWake", the state
AppKit cannot name (`NSWorkspaceDidWakeNotification` fires for both).

The gate now reads the thing it is actually about. `activity_macos` subscribes
to powerd through `IOPMConnection`, which reports every Sleep / DarkWake /
FullWake transition as the complete capability set of the new state and reads
the current set on demand, so every input is a level: nothing pairs, a missed
event is corrected by the next, no reconciler timer exists. The console level
(fast user switching) comes from `CGSessionCopyCurrentDictionary`, with the
AppKit session edges forwarded as hints and the level re-read on every power
transition. A launch reads both levels before releasing its hold, so a
watchdog relaunch during a sleep transition no longer guesses "awake" (#952).

Three things decided the API:

- **Only `IOPMConnection` names a DarkWake.** DTS states plainly that the
  public API does not expose DarkWake at all: `IORegisterForSystemPower`
  delivers `kIOMessageSystemHasPoweredOn` for a DarkWake as for a full wake,
  so a gate on it cannot tell the one-second DarkWake blip #1281 was reported
  with from the full wake that followed it. The undocumented `IOPMrootDomain`
  "System Capabilities" registry key carries the same level but no events,
  which is what forced #1283 into polling.
- **It is an SPI, and that is accepted.** The functions are exported by IOKit
  since 10.6 and prototyped only in Apple's open-source `IOKitUser`; the
  shipping `pmset` is built on them. The hand-written `extern` is confined to
  `activity_macos.rs` and inventoried in `.agents/rules/objc-ffi.md`. OpenLogi
  is not App Store distributed.
- **Losing the SPI fails open.** If the subscription cannot be made the gate
  is told "permanent full wake" and follows the console alone, at error level.
  That is pre-0.8.2 behaviour (hardware usable, #656 unprotected); failing
  closed would leave an agent that can never touch hardware, which is the
  outage #1281 describes.

## 2026-08: The agent stays one process; a crossing edge gets a wire, not an event layer

The 2026-06 daemon split (#165) put the resident input machinery in
`openlogi-agent` and left the GUI an on-demand IPC client. Its two
cross-process abstractions have been production infrastructure since:
`openlogi-ipc` is the versioned, append-only wire, and `succession` owns the
one-process-per-role lifetime pattern (the agent negotiates as a peer, the
overlay serves one run as a subordinate, the GUI only reports mismatches).
This entry records the deliberate end of that road: the agent itself does not
split further, and no transport-agnostic event abstraction is built inside it.

Two facts decide it:

- **Every candidate cut crosses the hot path.** The agent's two
  permission-bearing roles — the CGEventTap hook (Accessibility) and HID++
  device I/O (Input Monitoring) — are not adjacent subsystems but two ends of
  one input loop: the hook feeds the action dispatcher, which performs HID++
  writes (DPI cycle) and OS injection, and HID++ gesture capture feeds the
  same dispatcher in the other direction. A hook/device process boundary puts
  IPC latency and a new failure mode inside button-press handling — the path
  the product exists to keep fast. The GUI/agent split worked precisely
  because its crossing edges are cold (config saves, snapshots, long-polls);
  no cold cut of the agent exists.
- **The isolation benefits already arrived by other means.** Crash recovery is
  launchd supervision (`KeepAlive = {SuccessfulExit: false}`); prompt
  containment is the dormancy gate (nothing user-visible before arming);
  orphan lifetime is `succession`. What a split would still add — the event
  tap surviving the seconds of a device-stack respawn — does not pay for a
  second TCC identity: bundle identity is the TCC primary key, so a new
  helper process is a new identity with zero existing grants, a mass
  re-grant event of the 0.6.24 class.

The standing doctrine for any edge that does someday cross a process boundary:
give it the treatment the overlay got — a versioned method on the
`openlogi-ipc` contract (append-only, golden-tested, `PROTOCOL_VERSION`
bumped) plus a `succession` role for the new process's lifetime — and cut
along the named seams (`startup::StateWatchers` is the message list of a
watcher-side wire, `lifecycle::Armed` is the consumer-side state list). What
is deliberately not built is an in-process event bus or transport-agnostic
event-source layer: it would tax every in-process edge with serialization
bounds, fallibility, and reconnection semantics that shared memory does not
have, in preparation for a boundary this analysis says should not exist.

Revisit if a platform forces a privilege split (a packaging world where
uinput access requires a system service), if sandboxing the device stack
becomes a requirement, or if a genuinely cold cut appears. The first move is
still a wire, not an abstraction.

## 2026-08: Device settings are keyed by identity, not by transport

A device's config key was derived from how it was reached, so the same mouse
on a receiver and on a cable became two devices: two entries, two carousel
cards, settings left behind on whichever link set them. The correlating value
was already read on both paths and thrown away — `DeviceStableId::from_parts`
took `serial` and `unit_id` and discarded both for receiver routes.

- Keys are now `unit:<hex>` or `serial:<s>`, with a persisted `links` table
  naming the routes the device has been seen on. That table is also the index
  that identifies a sleeping device when only its route is known, which is why
  it is stored rather than recomputed. It fixes a second bug in passing:
  unpairing mouse A from a slot and pairing B into it no longer hands B all of
  A's bindings, because the key is no longer the slot. Not retroactively,
  though — a pre-upgrade config records nothing about which device wrote a slot
  entry, so the first sighting after the upgrade still folds it into whatever
  now occupies the slot. Only from that point on is the entry keyed by unit and
  the slot empty.
- A device whose unit id reads all-zero keeps its route key and never
  correlates — degradation, not an assumption about hardware we cannot sample.
- Capabilities are measured per link, because they genuinely differ per link:
  a G502 LIGHTSPEED publishes `0x2121 HiResWheel` over its receiver and
  `0x00c2 DfuControlSigned` over USB, same firmware image either way (#660).
  The probe was never wrong; one device simply could not own both readings.
  Each link's capabilities are rewritten from the sighting that reached it, so
  the table describes the hardware rather than whatever a migration happened to
  leave behind. Settings that disagree between links become per-link overrides
  rather than one link overwriting the other.
- Migration is two-phase because a v4 direct key carries the unit id in the key
  string while a receiver key says nothing about the device: schema 4 → 5
  renames direct keys mechanically at load, and receiver entries fold into
  their canonical entry on the next online sighting. Until that sighting the
  legacy entry stays orphaned. Closing that window at load time by matching
  entries on identical `model_ids` was rejected — model ids are model-scoped,
  so two identical mice, one on a receiver and one cabled, would merge into one
  device. That is the property slot-keying protected, and it must not regress.

## 2026-08: Suppressions are `expect`, and tests are exempt by config

A sweep of every lint suppression in the tree (207 attributes, 247 lints) found
two systemic problems, both now fixed.

- **Tests restated the same exemption 78 times.** `unwrap_used`/`expect_used`
  stay at warn so product code has to state its panics, but every test module
  had copied `#[allow(…, reason = "idiomatic in tests")]` to opt out — about
  40% of all suppressions in the workspace, carrying no information. A root
  `clippy.toml` with `allow-unwrap-in-tests` / `allow-expect-in-tests` replaces
  all of them. Clippy's exemption covers `#[cfg(test)]` modules and `#[test]`
  functions; a free helper in a `tests/` integration file is the one shape it
  cannot see, so `openlogi-ipc`'s wire-format test keeps a file-level
  suppression. Build scripts are not tests and keep theirs too.
- **`allow` rots silently.** 20 suppressions no longer suppressed anything,
  including three module-wide `dead_code` blankets in `openlogi-assets` that
  had been inert since those modules became `pub mod` — and would have hidden
  real dead code the moment they went private again. Suppressions are now
  `#[expect]` by default, which fails the build once it stops being needed.
  `allow` survives only where `expect` cannot work: a lint that fires under
  some `cfg` but not others, one whose fulfilment differs between a crate's
  lib and test targets, and one raised inside a macro expansion (rustc does not
  credit an expectation with those, so it both suppresses the warning and
  reports itself unfulfilled). Each such site carries a comment saying which.
- **Both rules are now machine-checked.** `allow_attributes` and
  `allow_attributes_without_reason` join the lint table, costing three
  annotated exceptions and nothing else — the sweep had already left the tree
  compliant. One blind spot to remember: `allow_attributes` only sees outer
  `#[allow]`, so a module-wide `#![allow(…)]` — precisely the shape that rotted
  in `openlogi-assets` — still passes it. Adding them also disproved the
  first-pass rule that a `cfg_attr`-wrapped suppression always needs `allow`:
  two of the four turned out to work fine as `expect`.

Related: the seven file-wide `cast_*` blankets were narrowed to the functions
that need them, and most of their sites turned out not to need a suppression at
all — `cast_signed`/`cast_unsigned`, `&raw const`/`&raw mut`, `to_le_bytes`, or
a shared conversion helper. Linux CI showed `capture_linux`'s file-level
blanket was two-thirds dead (`cast_possible_truncation` /
`cast_possible_wrap`); the remaining `cast_sign_loss` sits on `clamp_u8`.

Supersedes the "`openlogi-hidpp` stays out on purpose (vendored)" note in the
shared-lint-set entry below: the hard-fork ruling retired that, and the crate
inherits `[lints] workspace = true` like every other.

Sweeping for rot is mechanical and worth repeating: rewrite every
non-`cfg_attr` `allow(` to `expect(`, run clippy, and each "lint expectation is
unfulfilled" is a suppression to delete. Run it on all three lanes — native,
`--target x86_64-pc-windows-gnu`, `--target aarch64-unknown-linux-musl` —
because CI has no macOS clippy job and a platform-gated suppression is only
evaluated on its own platform.

## 2026-08: Shared clippy lint set

The workspace adopted the shared ten-lint set (`assertions_on_result_states`,
`cast_possible_truncation`, `cast_possible_wrap`, `cast_sign_loss`,
`error_impl_error`, `exit`, `or_fun_call`, `ptr_as_ptr`,
`tests_outside_test_module`, `undocumented_unsafe_blocks`) on top of the
existing `pedantic` + `unwrap_used`/`expect_used` table.

- One table, inherited everywhere. `openlogi-desktop`, `openlogi-camera` and
  `openlogi-hook` carried hand-copied duplicates of `[workspace.lints]`, so any
  lint added to the workspace would have silently skipped them — three of the
  crates holding most of the FFI. Cargo rejects `[lints] workspace = true`
  alongside local overrides, so `openlogi-hook` moved its `unsafe_code` opt-out
  into its three platform modules. `openlogi-hidpp` stays out on purpose
  (vendored).
- `tests_outside_test_module` only recognises a literal `#[cfg(test)]`. Compound
  gates are written as stacked attributes (`#[cfg(test)]` then `#[cfg(unix)]`);
  an integration test under `tests/` carries a file-level `#![expect(…)]`
  because that file is already a test-only crate. Splitting the attribute also
  wakes `items_after_test_module`, so such a module belongs last in its file.
- `exit` gets a real `ExitCode` wherever the call site can return — `openlogi
  list` hands status 2 back to `main` — and a reasoned `#[expect]` where it
  cannot (the AppKit run loop, the watchdog threads, the update handover).
  Clippy does not look inside `define_class!`, so the menu-bar Quit body moved
  out of the macro rather than escape the lint by accident.
- Not adopted: the policy's `unexpected_cfgs` / `check-cfg = ['cfg(kani)']`
  entry. Nothing here uses Kani, and `unexpected_cfgs` already warns by default,
  so it would be dead configuration.

## 2026-08: Standalone raw-light boundary

Standalone lights such as Litra stay outside the HID++ receiver/paired-device
model and are normalized only at the shared agent and GUI device-record
boundary. This keeps the existing HID++ wire and routing semantics unchanged
while allowing future light drivers to share capability-driven controls.

- Persist brightness as a normalized percentage and temperature as Kelvin;
  native units and report encoding remain driver responsibilities.
- Use device serials for persistent raw-device keys. OS-node identifiers are
  runtime-only hints and must not silently become physical configuration keys.
- Advertise optional light controls through `LightCapabilities`; the GUI gates
  controls from those capabilities rather than from `DeviceKind::Light`.
- Serialize and coalesce per-device light writes in the agent so reconnect,
  camera automation, config reload, and manual commands cannot interleave at
  packet level.

## 2026-07: Infrastructure we keep custom instead of using a crate

A dependency audit replaced most general-purpose infrastructure code with
mature crates (`tempfile`, `which`, `plist`, `walkdir`, `xshell`, `sysinfo`,
`fs-err`, `backon`, `opener`, `etcetera`, and others — see the git history of
`FIXDRY.md` for the full list). The following stayed custom, deliberately:

- `openlogi-core::single_instance`: the `single-instance` crate uses different
  backends (for example abstract Unix sockets on Linux) and does not preserve
  OpenLogi's data-dir lock-file path, per-role names, and error classification
  closely enough to be a safe deletion.
- GUI helper launch keeps `/usr/bin/open -g -n` intentionally: it needs
  LaunchServices-specific flags to start the packaged agent under its own TCC
  identity, which generic opener crates do not expose. (Since 2026-08 it is
  the *fallback*: a registered login item is kickstarted through `launchctl`
  instead, which supervises the agent as well — `open` remains for
  unregistered installs and stays custom for the same reason.)
- Agent autostart install keeps direct `systemctl` calls because it is managing
  systemd user units, not merely opening or spawning an arbitrary program.
- Self-restart and `disclaim` launches stay custom because they are process
  identity / update lifecycle boundaries, not generic command orchestration.
- `openlogi-hook`: event suppression/rewriting and foreground-app lookup are
  OpenLogi-specific and not covered cleanly by generic input crates.
- `openlogi-inject`: platform-specific action synthesis may overlap with
  `enigo`, but current semantics are narrower and more controlled.
- `openlogi-hid` / vendored `openlogi-hidpp`: the right path is upstreaming
  OpenLogi-specific fixes, not replacing the fork blindly.

## 2026-06: Fn is not a capturable trigger (macOS)

An instrumented `CGEventTap` probe during the function-key remapper design
(the spec lived in `docs/superpowers/` until 2026-08; full text at
[91fe5d80](https://github.com/AprilNEA/OpenLogi/blob/91fe5d80f3a2c16cf16061b3abb5a01d47fc8637/docs/superpowers/specs/2026-06-30-function-key-remapper-design.md))
settled why the Fn modifier cannot join the keyboard-remap trigger vocabulary:

- F1 arrives as keycode 122 **with** the `SecondaryFn` flag, but plain `Q` and
  `Fn+Q` are byte-for-byte identical, as are plain Shift and `Fn+Shift`;
  pressing Fn alone produces no event at all (not even `FlagsChanged`).
- The keyboard firmware holds Fn internal unless the key has a dual
  function-row meaning, so the flag attaches only to F1–F12.
  `Fn+<anything else>` is indistinguishable at the tap — firmware behavior,
  not something OpenLogi can code around at this layer.
- The only theoretical path is raw-HID reading below the OS event system
  (Karabiner/DriverKit territory) — a large subsystem with no guarantee a
  given keyboard exposes Fn there. Not pursued.
