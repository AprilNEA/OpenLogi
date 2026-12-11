# Vendored `gpui-pre-linux` 0.3.10

This directory is the crates.io `gpui-pre-linux` 0.3.10 source, kept locally so
OpenLogi can carry one Wayland fix while the workspace pins GPUI to `=0.3.10`.

- Upstream: <https://crates.io/crates/gpui-pre-linux/0.3.10>
- Crate checksum: `7c6ffd2dce7b75cce0bb3382994912f84c2a05389a4a236bb8bd72cb098fc083`
- License: Apache-2.0; `LICENSE-APACHE` is kept in this directory
- `Cargo.toml.orig` and the crate's own `Cargo.lock` are not included; the
  published `Cargo.toml` is used as-is.

## Carried patch

`src/linux/wayland/window.rs` guards `wp_viewport.set_destination`:

```rust
fn viewport_destination(size: Size<Pixels>) -> Option<(i32, i32)> {
    let width = f32::from(size.width) as i32;
    let height = f32::from(size.height) as i32;
    (width > 0 && height > 0).then_some((width, height))
}
```

The ring's layer surface is anchored to all four edges and starts at 0×0 until
the compositor configures it. When a fractional-scale event arrives first, the
old code wrote `set_destination(0, 0)`, a fatal protocol error, so the overlay's
Wayland connection died and the Actions Ring never opened above 100% scale.

Tests live beside the helper:

```sh
cargo test -p gpui-pre-linux --lib viewport_destination
```

The counter-proof is that replacing `(width > 0 && height > 0).then_some(...)`
with `Some(...)` makes `an_unconfigured_surface_gets_no_destination` fail.

## Removal

Remove this directory and the `[patch.crates-io]` entry once a
`gpui-pre-linux` release contains
[zed-industries/zed#61368](https://github.com/zed-industries/zed/pull/61368).

Latest checked: `gpui-pre-linux 0.3.16` (2026-12-07) still calls
`set_destination` unguarded.

When removing, also delete:

- the `[workspace] exclude = ["vendor"]` entry in the root `Cargo.toml`
- the `vendor/` exclusion in `.config/typos.toml`
- the `vendor` source line in `packaging/linux/package.nix`

Then bump `gpui-pre` and `gpui-pre-platform` together, run the full local gate,
and runtime-test KDE Plasma Wayland at 125%/145% and at 100%.

## Maintenance on a GPUI bump

This path patch is version-locked to 0.3.10: it only matches the workspace's
exact `gpui-pre`/`gpui-pre-platform` pins. Do not bump those registry pins
without handling this directory.

- **Default:** replace this directory with the matching new release, reapply
  the guard, update the checksum above, and rerun the focused tests and the
  runtime test. The surrounding code may have changed, so adapt the guard
  rather than applying the old hunk blindly.
- **Alternatively:** hold the GPUI bump until the upstream fix ships.
- **Never** bump only the registry pins. Cargo then ignores this 0.3.10 patch,
  warns that it was unused, and silently restores the bug.

### Alternatives if vendoring is not acceptable

1. Re-vendor and reapply on each bump (default here): self-contained, but a
   large review diff.
2. Hold the GPUI bump until zed#61368 ships: no vendor maintenance, but blocks
   unrelated GPUI updates.
3. Patch to a one-commit git fork instead of `vendor/`: small repo diff, but
   adds an external git source, `allow-git` policy, and a Nix output hash.
4. Upstream the Zed fix first and wait for a `gpui-pre` release: smallest
   OpenLogi diff, but no fix until then.
5. If upstream PR #2070 lands first, prefer that branch and close the duplicate.
