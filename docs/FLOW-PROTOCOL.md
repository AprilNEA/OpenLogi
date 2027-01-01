# Flow peer protocol v1 — wire specification

Companion to [FLOW-DESIGN.md](FLOW-DESIGN.md), which records *why* this
protocol looks the way it does (transport choice, encoding choice, BYON,
no-relay). This document is the *what*: the normative contract two OpenLogi
agents implement. The authoritative message schema is
[`flow.v1.proto`](../crates/openlogi-flow/proto/flow.v1.proto); this file
defines everything protobuf cannot express — framing, stream binding, state
machines, canonical byte forms, timeouts, and the evolution rules.

The schema lives under `crates/openlogi-flow/proto/` so code generation and
the wire contract cannot drift apart. This normative specification remains in
`docs/`; edits to either are reviewed against the evolution rules at the
bottom.

## Transport binding

- **QUIC** via `quinn` + `rustls`, mutual authentication with pinned Ed25519
  keys (design doc §Transport). ALPN: **`olf/1`**. The ALPN versions the
  *envelope*, not the message set — it changes only if the frame layout
  itself ever has to change, which the design intends never to happen.
- One connection per peer pair. Either side may initiate; if two connections
  race (simultaneous dial), the side with the lexicographically smaller
  public key closes its *outgoing* connection and keeps the incoming one.
  A dialer may race the TLS handshake to several addresses of one peer, but
  sends `Hello` on only the first that authenticates and closes the others,
  so the peer completes the same connection the dialer keeps.
  A trusted peer with a different nonempty `Hello.endpoint_instance` replaces
  the old connection immediately. This distinguishes an endpoint restart from
  simultaneous dials without waiting for the old connection's idle timeout.
  Peers without that field retain the key-order rule.
- **Control stream**: the connection initiator opens one bidirectional
  stream immediately; each side writes exactly one `Hello` frame and reads
  the peer's. This stream carries nothing else and stays open for the
  connection's lifetime (its closure is equivalent to connection close).
- **RPC**: one bidirectional stream per request — open, write one request
  frame, read one response, close. The stream is the correlation and the
  cancellation token (reset = cancelled). Responses are the request's paired
  response kind or `Error`.
- **Notifications**: one unidirectional stream per notification, one frame,
  FIN. QUIC makes short streams cheap; one-shot streams avoid inventing an
  ordering relationship between unrelated notices.
- **Bulk data**: rides the same bidirectional stream as the fetch that asked
  for it (`ClipboardData` head, `Chunk`*, `ChunkEnd`).
- **Datagrams**: `Ping`/`Pong` only (RTT + application liveness; QUIC
  keepalive only proves the transport). Datagram loss is acceptable by
  definition; anything that must arrive rides a stream.

| Frame family | Carried on |
|---|---|
| `Hello`, `HelloReject` | control stream |
| `PairStart→Prompted`, `PairReveal→Revealed`, `PairConfirm→Outcome`, `GetPeerInfo→PeerInfo`, `HandoffRequest→Accept/Reject`, `ClipboardFetch`/`FileFetch`→`ClipboardData`+`Chunk`*+`ChunkEnd` | one bi-stream per request |
| `PairAbort`, `AnnounceDevices`, `PeerState`, `HandoffResult`, `HandoffCancel`, `ClipboardAnnounce`, `ClipboardSettled` | one uni-stream each |
| `Ping`, `Pong` | datagrams |
| `Error` | response position on any bi-stream |

## Framing

Every stream payload and datagram is a sequence of frames:

```
┌──────────┬───────────┬──────────┬─────────────────┐
│ kind u16 │ flags u16 │ len u32  │ payload (len B) │
│   LE     │ LE, =0    │   LE     │ protobuf bytes  │
└──────────┴───────────┴──────────┴─────────────────┘
```

- `kind`: a `FrameKind` value. The all-zero header is invalid by
  construction (`Hello` is 0x0001), so a zeroed buffer can never parse as a
  meaningful frame.
- `flags`: reserved, must be sent as 0. A receiver seeing unknown flag bits
  must not guess: drop the frame if it is a notification, answer
  `Error UNSUPPORTED_FLAGS` if it is a request. (Future use: e.g. payload
  compression — a capability would gate *sending* it, the flag would mark
  the frame.)
- `len`: payload byte length. Caps: **1 MiB** general, **64 KiB** for
  `Chunk`. Oversized: close the offending stream, answer
  `Error TOO_LARGE` where a response is expected. The caps bound memory per
  frame; bulk payloads of any size are sequences of capped chunks.
- Unknown `kind`: on a uni-stream, skip `len` bytes and ignore (this is what
  makes new notifications backward-deployable); as a request on a bi-stream,
  answer `Error UNSUPPORTED_KIND`. Decode never desyncs: the envelope always
  says how much to skip.
- Payloads are protobuf (`openlogi.flow.v1`); a payload that fails to decode
  as its kind's message is `Error INVALID` / frame-drop by the same
  notification-vs-request rule.

## Connection lifecycle & negotiation

```
dial ──► TLS (pinned-key verifier) ──► Hello exchange ──► trusted session
                    │                        │
                    │ unknown key            │ version disjoint / key mismatch
                    ▼                        ▼
             untrusted session          HelloReject + close
             (pairing family only)
```

1. TLS: the verifier accepts a pinned peer key → session starts *trusted*;
   accepts an unknown key only while pairing mode is active → session starts
   *untrusted*. Only one untrusted connection at a time holds the **pairing
   slot**. It claims the slot after the `Hello` exchange succeeds and
   releases it when pairing completes or the connection closes, so a failed
   or abandoned dial never locks pairing out. Any other unknown peer is
   closed with application code 3 (`pairing busy`).
2. Both sides send `Hello`. `agreed = min(proto_max_A, proto_max_B)`; if
   `agreed < max(proto_min_A, proto_min_B)` → `HelloReject VERSION_DISJOINT`
   and close (the GUI names which side is stale). `Hello.public_key` must
   equal the TLS identity → else `HelloReject KEY_MISMATCH`.
   `Hello.session_nonce` is 16 bytes from the OS CSPRNG, drawn fresh for
   every connection and never reused. It makes each connection's `Hello`
   transcript unique, and pairing binds to that transcript.
   `Hello.endpoint_instance` is a separate 16-byte random value drawn once per
   bound endpoint and shared by its connections. It identifies an endpoint
   lifetime, not an ordering between concurrently running agents.
3. On an **untrusted** session, only link-family and pairing-family frames
   are legal; anything else is answered `Error NOT_PAIRED` and ignored.
4. On becoming trusted (pinned key, or pairing just completed): each side
   sends `AnnounceDevices` and `PeerState` unsolicited. Reconnect repeats
   them — every state notification is the *whole* current state with a
   revision, so a lost notice heals on the next.

Send-gating: after `Hello`, a peer never sends a frame kind, field, or
semantic introduced later than `agreed`, and never sends a
capability-gated family the peer did not list. Decode tolerance (unknown
kinds/fields skipped) is the safety net, gating is the contract.

## Pairing

Trust ceremony (design doc §Transport chose pinned keys; this is how pins
are created). Runs on an untrusted session. The ceremony is
**commit-then-reveal**: A commits to its nonce before it sees B's nonce, and
B picks its nonce before A reveals. Neither side can pick its nonce after it
sees the other one.

```
A (initiator)                       B (responder)
│ ── PairStart{commit(nA)} ──────► │  B shows who is pairing, no code yet
│ ◄─ PairPrompted{timeout, nB} ─── │  B's deadline starts
│ ── PairReveal{nA} ─────────────► │  B checks nA against the commitment
│ ◄─ PairRevealed ──────────────── │  both sides show the code now
│        (users compare the 6-digit code on both screens)
│ ──── PairConfirm ──────────────► │
│ ◄─── PairOutcome{PENDING_LOCAL} ─│  (B's user hasn't confirmed yet)
│ ◄─── PairConfirm ─────────────── │  (B confirms; roles are symmetric)
│ ──── PairOutcome{PAIRED} ──────► │  both persist the peer key; session
│                                  │  becomes trusted in place
```

- **Nonces**: `nA` and `nB` are 16 bytes each from the OS CSPRNG, drawn
  fresh for each ceremony. They are separate from the `Hello` session
  nonces.
- **Commitment**: `PairStart.nonce_commitment =
  SHA-256("openlogi-flow-pair-commit-v1" ‖ pkA ‖ pkB ‖ nA)` (32 bytes),
  with `pkA` = initiator key and `pkB` = responder key. B answers a
  commitment of any other length with `Error INVALID`. If `PairReveal.nonce`
  does not open the commitment, B answers `Error INVALID` and aborts with
  reason `CODE_MISMATCH`.
- A side may show the code only after the reveal step: B after the
  commitment check, A after `PairRevealed`. A `PairConfirm` that reaches B
  before its commitment check is a protocol error. B's `PairConfirm` may
  reach A before `PairRevealed`, because the two travel on different
  streams: A keeps it and answers `PENDING_LOCAL`, and still shows the code
  and confirms only after `PairRevealed`.
- Completion condition: a side considers pairing complete when it has both
  **sent and received** a `PairConfirm`; it persists the peer's key and
  answers/expects `PairOutcome{PAIRED}`.
- **Code derivation (SAS)**: both sides compute
  `HKDF-SHA256(salt = hA ‖ hB, ikm = pkA ‖ pkB ‖ nA ‖ nB, info = "openlogi-flow-sas-v1")`,
  take the first 4 output bytes as a big-endian integer, `mod 1_000_000`,
  and render the result as 6 digits. `pk` = the 32-byte Ed25519 keys, `n` =
  the pairing nonces, and `h` = SHA-256 of each side's encoded `Hello`
  payload on this connection. Every input is ordered by **role**
  (initiator first), never by byte value.
- **Why this authenticates**: a man-in-the-middle terminates two distinct
  sessions. In each session it must fix its own nonce before it learns the
  honest peer's nonce. It therefore cannot steer the two codes to match;
  each attempt succeeds with probability 10⁻⁶. The human comparison is the
  authentication.
- Fixed test vector (keys `00..1f` / `20..3f`, nonces `00..0f` / `10..1f`,
  `h` = SHA-256 of `"initiator hello"` / `"responder hello"`): commitment
  `8d89a09a832cc87779e32053024ef40dbe98bacaacefb05ff934eda83902b31f`,
  code `469603`.
- Abort paths: `PairAbort{USER_CANCELLED | CODE_MISMATCH}` from either side;
  `PairOutcome{TIMEOUT}` after `PairPrompted.timeout_ms` (default 120 s), and
  `PairAbort{TIMEOUT}` from a side whose deadline passed, so the other side
  does not wait out its own;
  `PairOutcome{REJECTED}` if a user declines. All abort paths discard the
  pairing nonces and the code; retry starts a fresh connection with fresh
  nonces.

## Device identity

Two `DeviceIdentity` values denote the same physical device iff their
`ids` sets intersect on any entry (kind + canonical bytes equal). Canonical
byte forms:

| `IdentifierKind` | canonical `value` |
|---|---|
| `SERIAL` | the serial string's UTF-8 bytes, no padding/case folding |
| `UNIT_ID` | HID++ 0x0003 unitId, 4 bytes big-endian |
| `BLUETOOTH_ADDRESS` | 6 bytes, transmission order (MSB first) |

A peer announces every identifier it can obtain for a device; correlation
strengthens as transports contribute more identifiers. Bluetooth-direct
devices may expose only `UNIT_ID` + `BLUETOOTH_ADDRESS`; receiver-paired
devices typically expose `SERIAL` + `UNIT_ID`. `name`, `category`, `models`
are presentation/diagnostics and never correlate.

## Device presence

A host's own inventory notices late that a device left, and can miss it. Each
host therefore joins its inventory with what its peers send. A peer holds a
device from the moment

- its `PeerState.held` starts to list the device. The first `PeerState` of a
  connection starts nothing: it does not say when the peer got the device;
- its `HandoffRequest` names the device. The sender reads the device over
  HID++ before it asks, so a receiver whose inventory still lists the device
  must not refuse the request for that;
- its `HandoffResult` reports the device as arrived.

The hold ends when that peer stops listing the device, when another peer holds
it, or when the local inventory sees the device connect.

States, requests and results travel on separate streams, so one can arrive after
another that was sent later. `HandoffRequest.state_revision` carries the sender's
latest `PeerState` revision after its asynchronous HID checks. The inventory
can observe a departure between those checks and the revision snapshot. When
the outgoing task finishes, the sender always publishes a strict successor,
including on timeout or cancellation, so an equal-revision negative state
cannot leave the request's hold behind indefinitely. Each arrived
`DeviceArrival.state_revision` carries the receiver's revision when that device
was first observed, before publishing its arrival. Partial results and replays
retain each device's original revision, even if it has since left.

A `PeerState` without the device ends a hold only when its revision is strictly
newer than the hold's evidence, or on a connection newer than the hold. Starting
a hold also checks the latest cached state, so a negative state that overtook
the request or result releases it immediately. Positive states advance the
hold's revision without lowering a newer request's boundary. These revisions
belong to the same sender; hosts never compare clocks.

Position evidence keeps a separate per-device revision boundary after local
arrival and sleep. A request or arrival older than that device's boundary
changes neither its holder nor its last known place. A whole `PeerState` at or
before any of that sender's recorded boundaries is stale and is ignored. The
sender's completion publication is newer than every completed request or
arrival, so the latest state remains admissible. A new peer connection clears
the boundaries. A late state cannot erase a returned keyboard's next follow-up.

The revision fields are optional protobuf additions. Old peers ignore them and
omit them when sending. A hold without a revision keeps the conservative rule:
the peer must first list the device, or reconnect, before a negative state can
release it. Update both computers to recover from an overtaken arrival result;
mixed versions can still leave a returned device counted as away.

A sender still tries a device that its inventory lists but a peer holds, since
the device can have come back unseen. The device goes along when it answers, and
is left out when it does not.

`held` lists only devices the sender's own inventory saw connect since a peer
last held them. A host that takes a device to be back because its holder let go
does not list it: the holder would read its own report as news, and two hosts
could take the device from each other without end.

## Handoff

State machine, sender view (receiver mirrors it):

```
IDLE ──edge trigger──► REQUESTED ──Accept──► SWITCHING ──arrival confirmed──► DONE
                          │                     │    ▲
                          │ Reject/timeout      │    │ HandoffResult
                          ▼                     │    │ (uni, by transfer_id)
                        IDLE ◄── set_current_host failed:
                                 send HandoffCancel{SWITCH_FAILED}
```

- The sender **never** issues `set_current_host` before `HandoffAccept`.
  After issuing it the sender is blind to the device (the radio has left);
  everything after that point is the receiver's to report.
- Before accepting, a receiver with a known Bolt slot subscribes to link
  changes for the requested physical unit. A matching link-up and fresh
  pairing record can confirm arrival. A read of the slot's unit ID can
  also confirm it if the notification is missed or the radio wakes late.
  A verified Bolt arrival updates which host holds the device even if
  both inventories still list it as online. Full inventory updates can
  confirm arrivals on every transport.
- The first confirmed pointing device places the cursor at the entry edge.
  Each device counts once toward the transfer result. A confirmed Bolt
  return also starts the normal reconnect settings replay.
- A device can take longer than `arm_timeout_ms`. The result still goes out
  when the window closes, so that neither side waits, and `PeerState` reports
  the late arrival. The receiver watches for the late devices until 15 s after
  its accept; a pointing device that arrives by then still places the cursor.
- Once no pointing device is on its way, the receiver does not make the user
  wait for the other devices. A crossing on its side ends the transfer with
  the outcome so far and starts a transfer of its own.
- A device that sleeps when the user crosses cannot be switched. The sender
  remembers it and sends it in a transfer of its own when it next connects
  there, while the pointing device it missed is at the peer. This covers only
  devices that were last on the sender or are already coming there and do not
  move the cursor, once per device connection. An incoming request preserves
  the plan and enrolls the non-pointing devices it brings. Even an empty plan
  stays available for such requests. A returning mouse request pauses the plan;
  only its confirmed arrival ends it. Cancellation or the arrival deadline
  resumes it if the mouse stayed at the peer. A paused follow-up that wrote
  nothing withdraws (`HandoffCancel{SUPERSEDED}` after acceptance) and regains
  its attempt; a failed attempt does not.
- A receiver without a plan creates a reverse plan when it accepts a mouse
  transfer. If only the keyboard arrives, the receiver sends it back after the
  mouse's arrival deadline. If the mouse arrives, that reverse plan ends.
  Losing the peer link ends either kind of plan. These rules preserve manual
  Easy-Switch choices and do not retry failures until a device reconnects.
- The follow-up proofs in `proofs/OpenLogi/FlowFollowUp.lean` assume two hosts,
  one mouse and one keyboard, current arrival evidence and settled inventories,
  and arrivals within the late-arrival watch. Finite follow-up traffic also
  needs finitely many external reconnects: infinitely many reconnects can
  reset a failing device's once-per-connection attempt infinitely often.
- `transfer_id` is random per attempt and is the idempotency key: a
  duplicate `HandoffRequest` (sender retry after a lost response) is
  answered from the existing transfer's state, never double-armed.
  `ALREADY_PENDING` rejects a *different* transfer while one is armed.
  A cancel received before its request is remembered in the same bounded
  64-entry completed-transfer cache. The late request receives a zero-window
  accept and a cancelled result instead of arming and blocking a new crossing.
- Multiple devices (keyboard-follow) ride one request; per-device outcomes
  come back in `HandoffResult.arrivals`. Partial arrival is reported, not
  rolled back — the devices that moved are usable, the UI says what stalled.
- Defaults: `arm_timeout_ms` 3000; sender give-up = accept's
  `arm_timeout_ms` + 2000 of network slack. A sender that gives up late
  simply logs a stale `HandoffResult`.
- `EntryPoint.side` is pre-translated to the **receiver's** frame by the
  sender's layout config; `t` is normalized 0..1 along the sender's exiting
  edge; the receiver maps proportionally onto its own exposed edge segments
  (per-display segments, not a union bounding rect) and clamps to the
  nearest valid point.

### Windows wheel direction after handoff

On a mouse with native scroll inversion, Windows can deliver wheel input as
soon as the radio reconnects. OpenLogi restores the receiving host's saved
direction through HID++ `0x2121`. If you scroll immediately, the first
notch can go the opposite way before the mouse accepts that setting.
Flow keeps the setting per device and allows wheel input during this interval.
The Windows low-level mouse hook reports a wheel delta without a source mouse
identifier. [Windows mouse hook event fields](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-msllhookstruct)

For diagnosis, compare the receiving agent's `Flow handoff armed` timestamp
with the wheel-mode readback. With `openlogi_device::write::hires_wheel=debug`
enabled, `wheel mode written and verified` records the applied setting and
`wheel mode already set` records a matching read. `HandoffResult` reports
which devices arrived. Settings can finish applying afterward.

## Clipboard & files

Pull-based: a holder announces what it has, and a peer fetches what it wants.
When a holder announces and when a peer fetches is each side's own policy. The
frames are the contract.

A peer can wait for a paste and fetch then, through the delayed rendering every
target OS supports (NSPasteboard promises, Windows delayed rendering,
X11/Wayland by construction). OpenLogi does not wait, which needs no rendering
hooks. It announces its clipboard to a peer as soon as that peer accepts a
handoff that a crossing started, and the peer fetches it at once. Text is there
ahead of the keyboard that pastes it; files can take longer.

- `ClipboardAnnounce{sequence, formats}` goes only to a connected trusted peer
  that listed `CLIPBOARD_TEXT`. `sequence` is a monotonic per-peer generation,
  which can start again on a new connection; announces for stale sequences are
  ignored, fetches quoting a superseded sequence are answered `Error INVALID`.
- `ClipboardFetch{sequence, mime, offset}` → `ClipboardData` + `Chunk`* +
  `ChunkEnd`. `offset` resumes an interrupted transfer; `ChunkEnd.sha256` (when
  present) covers the assembled bytes from the requested offset. OpenLogi
  answers only the peer it announced the contents to, and any other with
  `Error INVALID`.
- Text is `text/plain;charset=utf-8`. OpenLogi neither offers nor fetches more
  than 1 MiB of it; larger text is skipped whole, never truncated. It always
  announces `sha256`. A receiver that already holds the text can skip the fetch,
  but the holder then does not learn that both have it. OpenLogi therefore
  fetches it and leaves its clipboard as it is.
- A holder must not announce contents their program marked as private, as password
  managers do. On Windows those are contents placed with the clipboard format
  `ExcludeClipboardContentFromMonitorProcessing` or `Clipboard Viewer Ignore`,
  or with `CanUploadToCloudClipboard` set to 0.
- Files (`CLIPBOARD_FILES`): the announce lists mime
  `application/x-openlogi-files`; its fetched payload decodes as `FileList`;
  each file then streams via `FileFetch{sequence, file_index, offset}` with
  the identical bulk shape. A `relative_path` that ends in `/` is a folder, which
  comes before what is in it and is not fetched. `relative_path` must be
  relative, `/`-separated, free of `..` — the receiver rejects violations and
  places files under its own download directory.
- A list holds at most 100 MiB of files, 1000 files and folders, and 1 MiB once
  encoded. Every name in it must be one that Windows, macOS, and Linux can
  create, and no two paths may differ in case only. OpenLogi checks this on both
  ends and skips a copy that breaks a rule as a whole. It leaves out links.
- `ClipboardSettled{sequence}` tells the holder that the receiver is done with the
  files of that generation: they are on its clipboard, or it keeps what was copied
  there since. The holder then does not announce that copy to it again. A fetch
  does not count, because what was fetched can still fail to reach the disk or the
  clipboard. A peer that lists `CLIPBOARD_FILES` must send it. It sends the
  newest one again on every new connection, because a notification can be lost
  with its connection, but only to the same `Hello.endpoint_instance`: another one
  counts its generations from the start. Text has no such report: there the fetch
  counts.
- OpenLogi announces either files or text, never both. It announces files again
  on a later crossing until the peer reports them as settled. A newer announce or
  a copy made at the receiver ends a fetch of files.

## Robustness rules

- **Revisions**: every state notification (`PeerInfo`, `AnnounceDevices`,
  `PeerState`) carries a monotonic per-peer `revision`; receivers drop
  anything older than what they have. Notifications are whole-state, never
  deltas — loss heals on the next send, reconnect resends current state.
- **Idempotency**: `transfer_id` dedupes handoffs; `sequence` versions
  clipboard generations; pairing confirms are idempotent (re-received
  `PairConfirm` re-answers current `PairOutcome`).
- **Timeouts** are receiver-declared where one side waits on the other
  (`PairPrompted.timeout_ms`, `HandoffAccept.arm_timeout_ms`) so the two
  sides never disagree about who gave up first.
- **Local deadlines** bound what a silent peer can hold. They are local
  policy, not wire values. Defaults: TLS plus the `Hello` exchange must
  finish in **10 s**. Each inbound request or notification must deliver its
  frame and FIN within **10 s**; otherwise the receiver resets the stream
  with application code 4. At most **16** inbound handshakes run at once;
  the receiver refuses further dials before TLS starts.
- **Wall-clock time is diagnostics-only** (`sent_at_ms`, `modified_at_ms`);
  no protocol decision compares clocks across machines. Durations are
  relative milliseconds.
- **Path-agnostic** (BYON): nothing above assumes LAN — no broadcast, no
  MTU assumptions beyond QUIC's own, keepalive tolerant of high-RTT links,
  addresses are hints and identity is only ever the pinned key.
- Three-machine mesh: every exchange is strictly pairwise; `channel_to_me`
  is relative to the announcing peer, so N peers form N·(N−1)/2 independent
  sessions with no shared state.

## Evolution rules (the contract)

1. The envelope layout and the link family (kinds 0x0001–0x000F, `Hello`'s
   existing fields foremost) are **frozen forever**. New ALPN only if the
   envelope itself must change — intended never.
2. protobuf field numbers are never reused or renumbered; removal is
   `reserved N;`. `FrameKind` values are never reused; new kinds go at the
   end of their family range, new families take a fresh 0x10-aligned range.
3. Every enum keeps `*_UNSPECIFIED = 0`; receiving it (or an unknown value)
   where a decision is required is `Error INVALID`, never a silent default.
4. New frame kinds, fields with new *semantics*, and behavioral changes are
   introduced under a version bump (send-gated on `agreed`) or under a
   `Capability` (send-gated on the peer's list). Purely additive
   informational fields may ride the existing version — old peers skip them.
5. `proto_min` rises only as an explicit product decision, never casually.
6. Every kind and field carries a `since:` note in the proto file from v2
   onward; v1 is the baseline.
