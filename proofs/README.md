# Proofs

Lean 4 models of a few OpenLogi algorithms, and machine-checked proofs about them. This is a Lake project of its own: Cargo does not build it, and no shipped binary depends on it.

A proof covers the model, not the Rust code. Each model names the Rust source it describes; when that source changes, update the model in the same pull request.

| Module | Claim | Holds when |
|---|---|---|
| `DeviceLocks` | Device reads and writes never wait for each other in a circle, for any number of devices and requests | The assumptions listed in `Model.lean` hold. A device write that never returns can still keep others waiting |
| `CaptureOwnership` | While a mouse session runs, no other mouse session or restore can hand back its controls, and a restore that is stuck does not stop mice on other routes | A write that the system accepted finishes before its session ends. Keyboard sessions are not covered |
| `Leaders/Mouse` | The leader lines on one side of the mouse never cross, and every control gets a card | Every control is on the model, and no two cards share a height |
| `Leaders/Keyboard` | The leader lines of a keyboard never cross, and every key gets a card | Every key is on the image, and the measurements satisfy `Board.Valid` |
| `Leaders/Above` | A leader line passes a row of keys at least `KEY_CLEARANCE` to the side of each of them, or half of the narrowest gap between them where that is less | Always |
| `Leaders/Spread` | Cards that would overlap move apart to the positions with the smallest sum of squared distances from where they would like to be | The cards fit |
| `ReplyMatching` | A HID++ reply that comes late never answers another request | The device answers a request at most once, within `STALE_REPLY_GRACE` after its requester gave up |
| `ScrollCancellation` | Cancelling a wheel's input drops only what came before, and only from that wheel, also when the queue is full | Each session sends and cancels its input in order |
| `WriteOrder` | A setting write gets its turn once every earlier one is gone, and the device ends with the newest choice unless that write failed | Tickets follow request arrival order before concurrent dispatch; a write that ended changes the device no more |
| `WriteOrder.ConfirmedPolicy` | Disable Keys ends with the last accepted choice, also after reconnects and before that choice is saved | One keyboard on each route, and a retry after each reconnect succeeds |
| `LightWrite` | A light's settings end with the last edit that the light accepted, and a failed edit brings back nothing older | Every command gets one answer |
| `ConfigSync` | Once the config file stays as it is, the agent and the desktop app both have its content, for any number of writers | Every save takes the file lock and triggers a reload that succeeds. An editor that bypasses both is not covered |
| `HookPresses` | The action of a mouse button is held only while the hook tracks that press, so nothing stays held once every button is up | No button release is lost |
| `HostSwitch` | A queued linked host switch waits only for work on its own devices, then starts or is dropped, and a late restore never revives a dropped one | The clock advances, and every running device write ends |
| `FlowPresence` | Computers that tell each other which devices they hold stop doing so after finitely many messages, and then each one knows which devices are here | The inventories are right by then, and both computers send state revisions |
| `FlowFollowUp` | Once nothing moves, the keyboard is with the mouse, unless the user moved it or its one try on this connection failed. At most two keyboard moves follow the last mouse event | Two computers, one mouse and one keyboard, and the plans know where the mouse is |
| `ClipboardSync` | A text that comes through Flow never replaces something that the user copied after it was announced, the clipboard refuses the newest text for no other reason, and an older text never lands after a newer one | The check of the clipboard's counter, the write, and the next look at the counter are one step; anything else that raises the counter counts as a copy |
| `PairingCode` | An attacker between two pairing computers gets the same code on both with a chance of at most 1.00001 in a million | Commitments hide and bind, and the hash spreads evenly over the nonces |
| `GlideCurve` | A momentum glide covers `startSpeed * length`, for every shape and frame rate | Always, up to rounding |
| `CursorEntry` | A cursor that arrives through Flow lands on a display, away from every exposed edge | Displays do not overlap and are more than 3 units wide and high; every exposed edge on the entry side is longer than 2 units |

`CursorEntry.sliver_touches_edge` shows that the last condition is needed: when two displays are 2 units out of line, a cursor can enter through the sliver between them and touch the edge around the corner.

`FlowPresence.legacy_hold_can_stay` shows the same for state revisions: with an older peer that sends none, a device that goes to the other computer and comes straight back can count as away until either one connects again. The sender still offers such a device in the next handoff (`OutgoingDevice::claimed`).

The header of each file lists its full assumptions. Other theorems named `*_can_*` are counterexamples of this kind too, such as `ConfigSync.read_before_lock_can_strand_agent`.

A leader that only touches another one does not count as a crossing, in the models as in `routes_cross`.

The models use rational or real numbers, so no proof says anything about floating-point rounding.

## Layout

```
proofs/
  lakefile.toml           dependencies and Lean options
  lean-toolchain          the Lean version, tied to the Mathlib tag in lakefile.toml
  OpenLogi.lean           imports every module; generated by `lake exe mk_all`
  OpenLogi/
    DeviceLocks/          Model.lean, then one file per theorem
    Leaders/              Model.lean, Spread.lean, Uncross.lean and Above.lean for one edge of cards, then one file per device
    *.lean                model and theorems of one topic in one file
```

A topic starts as one file. Give it a directory when the model needs review against Rust separately from the proofs: reviewers compare `Model.lean` with the Rust source and read the theorem statements, and Lean checks the rest.

## Build and check

Install [elan](https://github.com/leanprover/elan), then run from this directory:

```sh
lake exe cache get    # download prebuilt Mathlib; about 8 GB on disk
lake build --wfail    # fails on `sorry` and on linter warnings
lake exe mk_all       # after you add or rename a file: lists it in OpenLogi.lean
lake lint             # unused arguments, missing doc strings
lake check            # replays the proofs in the kernel, rejects added axioms
```

Run all but the last one while you work. `lake lint` reads only what `OpenLogi.lean` imports, so CI also runs `lake exe mk_all --check`. `lake check` needs [bubblewrap](https://github.com/containers/bubblewrap), so it runs only on Linux, and takes about 15 minutes. CI runs all of them when this directory changes, as the `lean proofs` job; `cargo xtask ci lean` runs that job locally.
