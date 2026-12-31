# Proofs

Lean 4 models of a few OpenLogi algorithms, and machine-checked proofs about them. This is a Lake project of its own: Cargo does not build it, and no shipped binary depends on it.

A proof covers the model, not the Rust code. Each model names the Rust source it describes; when that source changes, update the model in the same pull request.

| Module | Claim | Status |
|---|---|---|
| `DeviceLocks` | Device reads and writes never deadlock, for any number of devices and requests | Planned |
| `LabelLeaders` | The leader lines of the mouse labels never cross | Planned; false until the Rust card order is fixed |
| `GlideCurve` | A momentum glide covers the same distance for every shape and frame rate | Planned |
| `CursorEntry` | A cursor that arrives through Flow lands on a display, away from every exposed edge | Planned |

## Layout

```
proofs/
  lakefile.toml           dependencies and Lean options
  lean-toolchain          the Lean version, tied to the Mathlib tag in lakefile.toml
  OpenLogi/
    DeviceLocks/          Model.lean, then one file per theorem
    LabelLeaders/         Model.lean, then one file per theorem
    GlideCurve.lean       model and theorems in one file
    CursorEntry.lean      model and theorems in one file
```

A topic starts as one file. Give it a directory when the model needs review against Rust separately from the proofs: reviewers compare `Model.lean` with the Rust source and read the theorem statements, and Lean checks the rest.

## Build and check

Install [elan](https://github.com/leanprover/elan), then run from this directory:

```sh
lake exe cache get    # download prebuilt Mathlib; about 8 GB on disk
lake build --wfail    # fails on `sorry` and on linter warnings
lake lint             # unused arguments, missing doc strings
lake check            # replays the proofs in the kernel, rejects added axioms
```

Run the first three while you work. `lake check` needs [bubblewrap](https://github.com/containers/bubblewrap), so it runs only on Linux, and takes minutes: run it before you merge.
