# Platform / cfg-gated code — macOS-green is a trap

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
[musl Clippy recipe](ci.md#linux-clippy--tests-from-macos) over the leaf crates.
The recipe leaves out `openlogi`, `openlogi-cli`, and `openlogi-assets`
(`ureq → ring`), plus `openlogi-flow`, `openlogi-agent`, and `openlogi-agent-core`
(`quinn → ring`): ring needs a cross C toolchain. Everything the recipe skips —
camera on Linux above all — is CI's alone to catch.
