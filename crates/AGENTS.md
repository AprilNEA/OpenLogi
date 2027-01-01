# Rust standards

These rules apply to every crate in this directory and to `xtask`. A crate's own
`AGENTS.md` adds its contract.

Edition 2024, MSRV = current stable (1.100). OpenLogi ships as an app and no crate
here has an external reverse dependency, so the floor exists only to give
`cargo install` users a clear error — it tracks stable rather than trailing it.
Reaching for a newly stabilized API is fine: raise `rust-version` and the `msrv`
CI job's `RUSTUP_TOOLCHAIN` together, and run `devenv update rust-overlay` so the
local toolchain matches CI. There is exactly **one** lint table, in the root `Cargo.toml`,
and every crate inherits it with `[lints] workspace = true` — never a private copy, or
the next lint added to the workspace silently skips that crate. A crate needing a
different level opts out **in source** (the `openlogi-hook` platform modules carry
`#![allow(unsafe_code, reason = "…")]`), because Cargo rejects mixing `workspace = true`
with local overrides. `openlogi-hidpp` inherits the table like everything else, hard
fork or not.

Workspace-wide clippy *configuration* lives in `.cargo/clippy.toml`, which
`.cargo/config.toml` hands to Clippy through `CLIPPY_CONF_DIR`. It currently
carries `allow-unwrap-in-tests` / `allow-expect-in-tests`, so test code never needs to
restate that exemption by hand.

The table: `unsafe_code = "deny"` (opt out per item with `#[expect(unsafe_code,
reason = "…")]` plus a `// SAFETY:` comment), `clippy::pedantic` at warn,
`unwrap_used`/`expect_used` at warn, plus the shared lint set —
`assertions_on_result_states`, `cast_possible_truncation`, `cast_possible_wrap`,
`cast_sign_loss`, `error_impl_error`, `exit`, `or_fun_call`, `ptr_as_ptr`,
`tests_outside_test_module`, `undocumented_unsafe_blocks`. `allow_attributes` and
`allow_attributes_without_reason` machine-check the suppression rules below. What that
changes day to day:

- Every `unsafe` block needs a `// SAFETY:` comment saying why it is sound. Check each
  fact in the comment against the documentation or source of the function you call,
  because no lint can: a review of the Windows hook and `spaces.rs` found comments that
  cite a "documented usage" that Microsoft warns against, and a "live" handle that the OS
  may already have removed. State whether foreign code copies, retains, or borrows each
  pointer.
- `assert!(r.is_ok())` / `assert!(r.is_err())` are rejected — unwrap the `Result` (in a
  test module that already allows it) or give the assertion a message.
- Tests use `expect`/`unwrap` freely: `.cargo/clippy.toml` exempts `#[cfg(test)]`
  modules and `#[test]` functions, so **do not** add a suppression for it. The one
  shape clippy cannot see is a free helper in a `tests/` integration file, outside any
  `#[test]` fn — that file needs a `#![expect(clippy::expect_used, reason = "…")]`.
  Never route around the lint with `unwrap_or_else(|e| panic!("…: {e}"))` — that is
  the same panic with the check switched off. The one honest use of that form is a
  *dynamic* panic message, where `expect` would need a `format!` that allocates on the
  happy path (`expect_fun_call`).
- A test module gated on more than `test` needs stacked attributes (`#[cfg(test)]` then
  `#[cfg(unix)]`), not `#[cfg(all(test, unix))]`, which clippy reads as a test outside a
  test module. Integration tests under `tests/` carry a file-level
  `#![expect(clippy::tests_outside_test_module, reason = "…")]`.
- `std::process::exit` needs `#[expect(clippy::exit, reason = "…")]` naming why that call
  site cannot hand an `ExitCode` back to `main` instead.

### `expect` by default, `allow` only when `expect` would break

`#[allow]` goes quiet the day it stops suppressing anything, so suppressions rot in
place. `#[expect]` reports itself unfulfilled instead, which `-D warnings` turns into a
failure. `allow_attributes` enforces this — but only for outer `#[allow]`. A module-wide
`#![allow(…)]`, the shape that rots worst, is invisible to it, so the ast-grep guard
`workspace-no-inner-allow` rejects that shape instead.

Two cases where `expect` is wrong and `allow` is correct. Each keeps its `allow` plus
an `#[expect(clippy::allow_attributes, reason = "see above")]` and a comment saying which
case applies — riding the same `cfg_attr` predicate when there is one:

- **Fulfilment differs between a crate's targets.** A `dead_code` suppression on a
  helper that only the tests call is fulfilled in the `--lib` build and unfulfilled in
  the `--test` build; `--all-targets` compiles both, so one of them always warns. Being
  `cfg_attr`-wrapped is *not* itself a reason to reach for `allow` — check.
- **The lint is raised inside a macro expansion.** rustc does not credit an expectation
  with such a lint: it suppresses the warning *and* reports itself unfulfilled.
  Confirm first that the lint still fires on the current toolchain: Clippy 1.100
  stopped raising `double_must_use` on the methods that `#[async_trait]` generates.

A lint that fires only under some `cfg` is not a third case: put the `expect` behind
that `cfg`. `platform::os_version` returns `Some(…)` on macOS, so `unnecessary_wraps`
fires only there, and `#[cfg_attr(target_os = "macos", expect(…))]` holds on every lane.

Scope a suppression to the item that needs it. A file-level `#![expect(cast_…)]` also
covers every cast added to that file later, which is how a bounded-by-construction
argument silently becomes a blanket one. Prefer removing the need instead: `cast_signed`
/ `cast_unsigned` for bit-reinterpreting casts, `&raw const` / `&raw mut` for raw-pointer
coercions, `to_le_bytes` for byte splitting, or one shared conversion helper carrying the
single suppression when a file converts the same pair of types over and over.

Sweeping for rot is automated. `stale-allows.yml` runs weekly on Linux, Windows, and
macOS: `cargo xtask lint sweep-allows` removes each `allow` in turn and records which of
its lints fire, and `cargo xtask lint merge-allows` fails on a lint that fires on no
platform. Rewriting `allow(` to `expect(` and collecting the unfulfilled ones is not a
sweep: an `allow` is only legitimate when its lint is silent in some build, so every
legitimate one would come back unfulfilled. Locally, `sweep-allows` checks the current
host only; `stale` in its table means silent here, not stale everywhere.

Encode invariants in the type system instead of checking them at runtime:

- Wire/firmware values get typed wrappers: `num_enum` for discriminants, `bitflags`
  (`from_bits_retain` when unknown bits are legal) for flag sets. Unknown wire values
  surface as **errors** (`UnsupportedResponse`-style), never as silent fallbacks.
- Write-only protocol sentinels stay in the encoder. Read-side and domain types
  exclude them with `Option`, `NonZero*`, or a validated newtype, converting to the
  sentinel only at the serialization boundary.
- Replace long parameter lists with Change/Params structs; make illegal combinations
  unrepresentable rather than validated.
- One domain fact has one mutable owner and one transition authority. Flags,
  `Option`s, caches, atomics, and loop locals may mirror it only as derived state
  published by that same authority; callers never coordinate separate writers to
  keep the mirrors aligned.
- Policy is an API, not a convention. When several crates must apply the same rule,
  the owning crate exports a function that applies it and returns a typed verdict
  (`openlogi_ipc::client::connect_as` → `ConnectError::Skew`) and keeps the raw input
  out of its public surface — a `pub` ingredient is an invitation to a second copy.
  Root `AGENTS.md` ("Single source of truth") has the trigger and the ast-grep guard
  each consolidation ships with.
- A `bool` parameter is boolean-blind at its call sites. When only a couple of
  combinations are ever used, split into intent-named methods
  (`enable_keys`/`disable_keys`, not `set_keys(usages, bool)`).
  Otherwise name the facts: a struct with named fields when they are independent
  (`ScanPass { complete, healthy }`), a sum type only when the erased
  combinations are truly meaningless — checked against persisted state, not
  just the current UI branches: `HiresWheel { Here, Elsewhere, Nowhere }`
  collapses a display precedence, while collapsing
  `(inversion_supported, inverted)` erased the configured-but-unsupported
  state a disabled toggle must still show. An `Option<bool>` encoding a genuine
  three-state is the same defect (`HidrawProbe { Accessible, Denied,
  NonePresent }`). `struct_excessive_bools` firing is the signal to re-type,
  not to `expect`.
- When a loop scatters mutable locals that feed one free decision function, fold
  the state and the rule into a sans-I/O object: events become named methods,
  the decision method is pure and takes an explicit `now`, and all I/O stays in
  the loop (`SpawnReflex`, `OneShotScan`; older precedents `RearmBudget`, the
  haptics `Budget`, `QueryState`). Tests then drive real transitions and cannot
  construct unreachable states; a total decision function earns one exhaustive
  truth-table test rather than scattered single-case asserts.
- A last-writer-wins slot (session, connection, request) carries its complete
  publication identity, not just a shared payload pointer or per-owner counter.
  Results and cleanup compare that identity before mutation; stale work must not clear
  or overwrite its successor.
- A representable but unreachable state is not alone a reason to refactor. Preserve
  its single-constructor, single-writer, or ordering proof in a load-bearing test or
  comment; re-type it when another constructor, writer, or lifecycle path appears.
- Lifecycles are typestate: stages are types, transitions consume `self`
  (`Booted::arm(self) -> Armed`), and a resource legal in only some stages
  travels inside the stage that may hold it — a third consumer then cannot
  exist by construction.
- Ownership models resources (`Retained<T>` in the ObjC FFI) and thread affinity is
  proven by types (`MainThreadMarker`, `!Send` handles), not by runtime checks.
- Caches and leases do not extend a lifecycle they merely borrow. Their cleanup is
  RAII, and reusable leases return only after dependent workers and OS handles have
  shut down.
- Native events improve freshness but are not completeness proofs. When an event source
  can be unavailable, coalesced, or dropped, keep bounded reconciliation, a timeout or
  watchdog, or last-good replay as the liveness path; the reconciled probe remains the
  authority.
- Libraries return `thiserror` types; binaries may use `anyhow`.

House style:

- **Root-cause fixes only.** Never layer compatibility shims over a broken abstraction —
  refactor it. Never change product code to work around a dev-environment quirk; debug
  the environment (or a release build) instead.
- **Prefer mature crates over hand-rolled logic** (retry/backoff, hashing, paths, …).
  Check `cargo tree | grep <candidate>` before adding a dependency and use `cargo add`
  so versions come from the registry. After ANY dependency change, verify that
  `Cargo.lock` still has one `gpui` package and one `gpui-kit` revision, without a
  second GPUI package identity from an extension.
- Module layout: a module with its own semantics is `foo.rs` (children in a sibling
  `foo/`); `foo/mod.rs` is only for pure namespace shells. Never both for one module.
- Sibling implementations that differ are an investigation signal, not proof that
  either is wrong. Establish the semantic reason first; without one, reuse the proven
  state shape instead of inventing an independent model.
- Platform-divergent code: once more than one function diverges, use one module per
  OS selected by a single `cfg` at the module declaration, with a thin facade owning
  the shared types and dispatch — `inject.rs` → `inject/{macos,linux,windows}.rs`,
  `autostart.rs` likewise — not a file interleaved with repeated
  `#[cfg(target_os = …)]` arms. Each platform file implements the same function
  names; a missing one fails that platform's compile, which is the same guarantee a
  trait would give here. Reach for a trait only when implementations genuinely
  coexist — runtime backend selection, test doubles, or a cross-crate seam
  (`HidBackend`) — never as ceremony around a compile-time-exclusive choice. A
  single small divergent function (`platform/os.rs`) stays inline. Splitting does
  not lift the cross-platform rule: the non-host files are only ever compiled by
  that platform's CI or a cross-lint, so [the platform rules](#platform-code-macos-green-proves-nothing)
  apply with full force.
- File size, coverage percentage, and complexity scores are investigation signals, not
  goals. Split a large file when it contains a coherent responsibility that deserves a
  real module; never manufacture a single-use abstraction only to improve a metric.
  Do not simulate structure with `// ---- section ----` banner comments.
- rustdoc every public item. Comments state non-obvious constraints only.
- Tests cover failure and edge paths, not just the happy path (state machines
  especially). No tautological tests that mirror the implementation; never weaken an
  assertion or special-case an input to make a test pass.

## rustdoc: intra-doc links break silently when impls move

rustdoc resolves a `Type::trait_method` link only while that trait is **in scope**, so
handing a hand-written trait impl over to a derive macro deletes the now-unused `use`
and silently breaks every such link — neither a compile error nor a clippy lint, only
the pre-push rustdoc gate catches it. Re-adding the import does not fix it either: a
doc link does not count as a use, so that just trades the broken link for an
`unused_imports` failure — write the trait method's full path instead. After any
refactor that moves impls between hand-written and generated, grep for doc links
naming that trait's methods.

## Platform code: macOS-green proves nothing

macOS-green proves **nothing** about `#[cfg(target_os = "linux")]` /
`windows` code. Recent agent failures that only showed up on CI Linux:

- Shadowing a crate-level constant with a local `const` of a different type
  (e.g. `LOGITECH_VENDOR_ID: u16` next to `use crate::LOGITECH_VENDOR_ID`
  which is `u32`) — E0255 / E0308, **only compiles on Linux**.
- Importing a name that only exists on another OS, or redefining one that
  master already exports from `lib.rs`.

When the diff touches a file or block that another OS compiles (any
`#[cfg(target_os = …)]`, in any crate), you MUST either:

1. Cross-check with devenv when available:
   `devenv tasks run openlogi:check-windows` (also
   `cargo xtask ci clippy-windows`), or
2. Manually re-read every changed cfg-gated file against **current master** for:
   - name collisions with existing `pub use` / `pub const` items
   - type mismatches (`u16` vs `u32`, `Option` arity, new enum fields)
   - call sites that gained args on master (e.g. `AppState::new`, `build_device_list`,
     `dispatch_action`) but the PR still uses the old signature

Do not claim "cross-platform green" without CI (or a local cross-lint) having
actually run those targets. `RUSTFLAGS=-D warnings` is global in CI — plain
warnings fail there too.

There is no Linux equivalent of the Windows task, and it cannot be complete if
there ever is: `openlogi-camera`'s Linux backend needs kernel headers
(`v4l2-sys` wants `linux/videodev2.h`), so it does not cross-compile from macOS
at all. For a Linux-only change outside camera, run the
[musl Clippy recipe](../.github/AGENTS.md#linux-clippy--tests-from-macos) over the leaf crates.
The recipe leaves out `openlogi`, `openlogi-cli`, and `openlogi-assets`
(`ureq → ring`), plus `openlogi-flow`, `openlogi-agent`, and `openlogi-agent-core`
(`quinn → ring`): ring needs a cross C toolchain. Everything the recipe skips —
camera on Linux above all — is CI's alone to catch.
