---
paths:
  - ".github/workflows/**"
  - ".github/actions/**"
  - "xtask/src/commands/ci.rs"
  - "xtask/src/commands/ci/**"
  - ".cargo/deny.toml"
  - ".config/typos.toml"
  - "rust-toolchain.toml"
  - "prek.toml"
  - "**/.ast-grep/**"
  - ".config/ast-grep/**"
  - "sgconfig.yml"
---

# Reproduce CI locally

`.github/workflows/ci.yml` is the source of truth for the PR test pipeline.
This file is the agent-facing map of every job in that workflow to a local
command. Keep them in lockstep: changing a `run:` in `ci.yml` without updating
this file and `cargo xtask ci` is a bug. Two xtask tests catch part of that
drift — `ci_yml_runs_what_this_runner_runs` compares the commands of the jobs
whose invocation does not depend on the host, and `every_ci_yml_job_name_resolves`
fails on a job name the runner cannot even name — but neither can check this
file, so it is on you.

`devenv tasks run openlogi:check` is the **full tier** of the host-OS pre-push
gate (fmt, clippy, tests, rustdoc). The local gate below defines when a package-local
diff may check its complete reverse-dependency closure instead. Neither tier is the
pipeline. macOS-green clippy does not compile linux cfg; it does not run typos,
ast-grep, MSRV, cargo-deny, Windows clippy, or the shell lint.

Do not claim a skipped job passed. Name it as not run in the PR Testing section.

## Local gate (hard stop before push — scale it to the affected graph)

The local gate keeps predictable failures off a PR update; CI then sweeps the
whole workspace on its other hosts. CI does not run for an ordinary branch push
that has no open PR, so never use it as a substitute for the local tier.

A **Rust-bearing diff** changes Rust source or an input that controls how the Rust
workspace builds or is validated. A truly non-Rust diff does not need Rust commands
merely because it is being pushed. Run the applicable checks from
[If you changed X, run Y](#if-you-changed-x-run-y) instead (shell, Nix, packaging, and so on).

For a Rust-bearing diff, derive the **affected package set** from the final tree:
every changed workspace package plus every workspace package that depends on one of
them, transitively. Run `cargo tree --workspace --target all --invert <changed>` for
each changed package and take the union of workspace packages in the output. Count
that set, not edited crate directories — changing only `openlogi-core` still affects
much of the application. When the set is uncertain, use the full tier.

**Affected-package tier** — allowed only when all of these are true:

- no Rust-bearing commit was rebased and no conflict was resolved since the last
  full gate;
- the diff changes no workspace-wide build or validation input: any `Cargo.toml`
  or `build.rs`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/**`, lint/format/hook
  configuration, devenv configuration, CI workflows, or the local CI runner.

Run fmt plus Clippy and tests for the whole affected set, not just the packages
whose files changed:

```sh
export RUSTFLAGS="-D warnings"
cargo fmt --all -- --check
cargo clippy -p <affected>… --all-targets -- -D warnings
cargo test -p <affected>…
```

Repeat `-p` for every package in the set. The mandatory pre-push hook still runs
full-workspace Clippy and non-GUI rustdoc before Git contacts the remote; this tier
does not authorize skipping that backstop.

**Full tier** — required after a Rust-bearing rebase or conflict resolution, for
any workspace-wide input above, when the affected set cannot be derived reliably,
or whenever a subsystem rule explicitly requires it:

```sh
export RUSTFLAGS="-D warnings"   # CI sets this globally; clippy `-D warnings` is not the same
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps \
  --document-private-items --exclude openlogi-ui --exclude openlogi-desktop \
  --exclude openlogi-overlay
# or: devenv tasks run openlogi:check
# every CI job this host can reproduce: cargo xtask ci
```

Exit non-zero in either tier → fix, rerun that tier on the final tree, then push.
Do not push a known-red tree "to see if CI likes it." CI is confirmation, not
the first compile.

The rustdoc step mirrors CI's `rustdoc (non-GUI crates)` job and catches what the
other three cannot: a broken intra-doc link is neither a compile error nor a clippy
lint. The GPUI crates are excluded because documenting them drags in the whole
graphics toolchain; everything else is covered by exclusion rather than by a list, so
a new crate is documented by default. The classic silent breakage — handing a trait
impl to a derive macro kills every `Type::trait_method` doc link — is explained in
`.agents/rules/rust.md`.

prek hooks (`prek.toml`): typos, `cargo fmt`, and the ast-grep guards at commit;
full-workspace clippy
**and rustdoc** at push (rust-scoped, so non-Rust pushes skip it). Hooks are a
backstop, not a substitute for running the gate yourself after a rebase.

### Push checklist (agents)

1. Rebase/merge conflicts fully resolved — no `<<<<<<<` left, no half-ported APIs.
2. Applicable local gate green on the **final** tree: non-Rust checks for a
   non-Rust diff; affected-package tier when none of the full-tier triggers above
   applies; full otherwise.
3. Additional pipeline jobs required by the diff run by name with
   `cargo xtask ci <job>…`. Skipped jobs stay named as not run — never claimed
   green. Mapping: [If you changed X, run Y](#if-you-changed-x-run-y).
4. If cfg-gated files changed (any `#[cfg(target_os = …)]` block, in any crate):
   cross-lint or hand-audit against master — macOS-green proves nothing there; see
   `.agents/rules/cross-platform.md`.
5. If wire types changed: `PROTOCOL_VERSION` above the latest release's (moved once
   per release, not once per change) and
   `cargo test -p openlogi-ipc --test wire_format` green — see
   `crates/openlogi-ipc/AGENTS.md`.
6. If locales changed: every `crates/openlogi-ui/locales/*.toml` carries the same keys
   as `en.toml` (new keys at the same position); run `cargo test -p openlogi-ui locale`
   for catalog parity and `cargo test -p openlogi-desktop i18n` for catalog wiring and
   desktop resolution — see `.agents/rules/i18n.md`.
7. Only then `git push` / force-push to the PR branch.

## How to run it

```sh
cargo xtask ci                    # every job this host can reproduce
cargo xtask ci --list             # job → command table
cargo xtask ci rustfmt docs       # named jobs (CI `name:` or job id)
cargo xtask ci --dry-run          # print each job's commands, run nothing
direnv exec . cargo xtask ci      # when cargo is only inside devenv
devenv tasks run openlogi:ci      # same as the command
```

The runner sets CI's semantic compiler env (`RUSTFLAGS=-D warnings`). CI also
sets `CARGO_INCREMENTAL=0` and wraps rustc with sccache; those only change how
compiler outputs are produced and reused, not what the jobs validate. A rustc
warning that host clippy `-D warnings` does not surface still fails CI.

## Job map (`ci.yml`)

| CI job | Local command | Who can run it |
|---|---|---|
| `rustfmt` | `cargo fmt --all -- --check` | any |
| `typos` | `typos --config .config/typos.toml .` | any (needs `typos`; included in the devenv shell) |
| `ast-grep` | `ast-grep scan`, then `ast-grep scan .github` | any (needs `ast-grep`; included in the devenv shell). The single-source-of-truth guards stored with their owners and registered in root `sgconfig.yml` |
| `publish closure` | `cargo xtask release check-publish` | any |
| `shell` | `prek run --all-files shellcheck shfmt`, then `sh packaging/linux/tests/install-smoke.sh` | Unix (needs `prek`, `shellcheck`, `shfmt`, and `dash`; all but dash are in the devenv shell). `prek.toml` owns the file set and shfmt's options. shfmt rewrites a misformatted script and then fails the job |
| `clippy` | `cargo clippy --workspace --all-targets -- -D warnings` | **Linux** is the CI job. Host clippy on macOS/Windows compiles a different `cfg` |
| `MSRV (cargo check, <os>)` | `RUSTUP_TOOLCHAIN=<rust-version> cargo check --workspace --all-targets` | macOS and Linux. `<rust-version>` is `rust-version` in the root `Cargo.toml` |
| `rustdoc (non-GUI crates)` | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items --exclude openlogi-ui --exclude openlogi-desktop --exclude openlogi-overlay` | any |
| `tests (linux)` | `cargo test --workspace --exclude openlogi-desktop` | Linux |
| `tests (macos, <arch>)` | `cargo test --workspace --all-targets`; the x86_64 leg adds `--target x86_64-apple-darwin` | macOS. CI runs both legs on Apple Silicon, x86_64 under Rosetta 2, so an Apple Silicon Mac can run either; `cargo xtask ci` runs only the host arch |
| `tests (windows)` | `cargo test --workspace --exclude openlogi-desktop` | **Windows** only — the one place the `cfg(windows)` tests execute; nothing reproduces it elsewhere |
| `cargo-deny` | `cargo deny --config .cargo/deny.toml --all-features --manifest-path crates/openlogi/Cargo.toml check` | any (needs `cargo-deny`; `nix run nixpkgs#cargo-deny -- …` also works) |
| `clippy (windows)` | `cargo clippy --workspace --all-targets -- -D warnings` | **Windows**. Elsewhere: `devenv tasks run openlogi:check-windows` (ring-free subset, not the full workspace) |
| `clippy (macos)` | `cargo clippy --workspace --all-targets -- -D warnings` | **macOS** only. CI runs it on Apple Silicon; it is the one job that lints the macOS `cfg` (`tests (macos)` compiles it, without clippy), and no other host can reproduce it |
| `wasm (portable crates)` | `cargo check -p openlogi-device-registry -p openlogi-hidpp -p openlogi-device --target wasm32-unknown-unknown` then `cargo check -p openlogi-core --no-default-features --target wasm32-unknown-unknown` | any (needs the `wasm32-unknown-unknown` std; devenv installs it) |
| `lean proofs` | `cargo xtask ci lean`, which runs `lake exe cache get`, `lake exe mk_all --check`, `lake build --wfail`, `lake lint`, and `lake check` in `proofs/`. CI runs it only when a file other than Markdown changes in `proofs/`. It checks the Lean models, so it does not notice a change to the Rust code that a model describes | Linux (needs [elan](https://github.com/leanprover/elan), `bubblewrap`, and about 9 GB of memory; about 13 minutes) |
| `CI results` | none — the aggregate every other job feeds, and the one status check the master ruleset requires. Passes when every job succeeded or was skipped by the path filter; fails on any failure or cancellation. `ci_results_needs_every_job` fails when a job is missing from its `needs` | n/a |

CI always sets `CARGO_TERM_COLOR=always`, `CARGO_INCREMENTAL=0`, and
`RUSTFLAGS=-D warnings`. Compilation jobs also set `RUSTC_WRAPPER=sccache`;
`cargo-deny` clears it because metadata probes rustc without compiling and the
job deliberately skips sccache setup. The Linux and macOS `clippy`, `MSRV`, and
`tests` jobs and Linux `rustdoc` keep Cargo's registry, git sources, and
`target/` on a per-job Namespace cache volume that only a push to master commits;
`.github/actions/cargo-volume` sets it up and empties `target/` once it passes a size
limit, because Cargo never prunes it. In the other jobs `rust-cache` stores only Cargo registry/git inputs
(`cache-targets: false`). sccache owns compiler outputs in every `ci.yml` compilation
job. PRs read the default branch's sccache objects but do not write their isolated
merge-ref cache.

The `fmt` job selects all workspace test jobs with the path filter in `ci.yml`. Source, fixture, test-resource, dependency, toolchain, and CI changes run those jobs; pure Markdown and unrelated design assets skip them. A second filter selects `lean proofs` when `proofs/` changes. The workflow still reports each skipped job, so required checks do not remain pending. PRs use the full PR diff; pushes use the full pushed range. Local test commands always run, regardless of changed paths.

### ast-grep rules

Load the [ast-grep skill](../skills/ast-grep/SKILL.md) for structural searches, rewrites, and rule authoring. The following constraints govern OpenLogi guards:

- Store each rule in the owning crate's `.ast-grep/rules/`, or `xtask/.ast-grep/rules/` for an xtask owner. A workspace-wide policy that no crate owns, such as the lint table in the root `Cargo.toml`, goes in `.config/ast-grep/rules/`. Cross-crate guards live with the owner, even when they inspect other crates.
- Register each rule directory in the root `sgconfig.yml`. Keep one project config. Rule `files` and `ignores` selectors are relative to that project root, not the YAML file.
- Preserve unique rule IDs and name the owner in the diagnostic. For the consolidation trigger, follow [Single source of truth](../../AGENTS.md#single-source-of-truth).
- Choose traversal depth for the intended relationship. Use `stopBy: end` only when the rule must search all ancestors or descendants.
- `ast-grep scan` skips hidden directories. A rule over `.github` (workflows, `.github/scripts`) runs in CI and `cargo xtask ci ast-grep` only through their explicit `ast-grep scan .github`; the prek hook passes staged files by name, which ast-grep scans even under `.github`. Check such a rule with `ast-grep scan .github`.
- Run `ast-grep scan` from the repository root after a rule or config change. The current tree must pass. Verify that the prohibited copy fails, the owner passes, and unrelated code passes. Use the pre-consolidation commit or a temporary fixture tree. Include a consumer in another crate when the guard applies across crates; `ast-grep test` snippets alone do not prove path selectors.
- When moving rules, compare rule IDs and contents before and after. Confirm that `ast-grep scan --inspect summary` loads every rule, then repeat the path checks above. Keep rule-directory ownership in `.github/CODEOWNERS`.

### MSRV trap

`rust-toolchain.toml` pins `channel = "stable"`. rustup honours that file over a
toolchain the job installs, so the MSRV job **must** set `RUSTUP_TOOLCHAIN` to
the floor or it silently checks stable. Reproduce it the same way.

### Linux `clippy` / tests from macOS

Host clippy on macOS is not CI's `clippy` job. For linux cfg outside camera:

```sh
cargo clippy --target aarch64-unknown-linux-musl \
  -p openlogi-hook -p openlogi-inject -p openlogi-hid -p openlogi-hidpp \
  -p openlogi-core -p openlogi-ipc -p openlogi-clipboard \
  -p openlogi-permissions --all-targets -- -D warnings
```

`openlogi-camera`'s Linux backend needs kernel headers and does not
cross-compile from macOS. Details: `.agents/rules/cross-platform.md`.

Linux CI tests **exclude** `openlogi-desktop`, but still run `openlogi-ui`'s
portable locale-parity test. The desktop end-to-end key-resolution tests run
only on macOS CI (`cargo test -p openlogi-desktop i18n`).

## If you changed X, run Y

| Diff | Run |
|---|---|
| anything Rust | the local-gate tier above; the pre-push hook always runs full-workspace Clippy and non-GUI rustdoc; `ast-grep` (the prek hook runs it over the staged files at commit) |
| `**/.ast-grep/**`, `.config/ast-grep/**`, `sgconfig.yml` | Follow [ast-grep rules](#ast-grep-rules): full scan plus prohibited-copy, owner, and path checks |
| crate publish flags, workspace path dependencies, `.config/release-plz.toml` | `publish-closure` |
| any `*.sh`, any file with a shell shebang, the `shellcheck` or `shfmt` hook in `prek.toml` | `shell` (it runs the same two prek hooks as a commit, over every script) |
| `#[cfg(target_os = …)]`, hook/inject/hid/camera platform files | `clippy-windows` proxy + the linux-musl recipe; say so if you cannot |
| `crates/openlogi-hidpp/**`, `crates/openlogi-device/**`, `crates/openlogi-core/**`, or any dependency they gain | `wasm` — those crates must keep building with no OS under them |
| `Cargo.lock` / `.cargo/deny.toml` / new deps | `cargo-deny` |
| `rust-version` or a newly stabilized API | `MSRV` |
| rustdoc / moved trait impls / hidpp derive | `rustdoc` |
| `crates/openlogi-ipc/**` or wire types | `cargo test -p openlogi-ipc --test wire_format` |
| `crates/openlogi-ui/locales/**` | `cargo test -p openlogi-ui locale`; also `cargo test -p openlogi-desktop i18n` when binary wiring or desktop resolution changed |
| `devenv.nix` / `.envrc` / `devenv.lock` | devenv CI: `(cd packaging && nix fmt -- --check ../devenv.nix)` and `devenv --no-tui shell -- true` |
| `flake.nix` / `packaging/flake.*` / `packaging/linux/**` | Nix CI: `(cd packaging && nix fmt -- --check flake.nix linux/package.nix linux/nixos-module.nix ../flake.nix ../devenv.nix)`, `nix flake check ./packaging --all-systems --no-build --show-trace`, and, for the deprecated root alias, `nix flake check --all-systems --no-build --no-write-lock-file` |
| `proofs/**`, or Rust code that a `Model.lean` or a proof header names as its source | `lean`; for the Rust code, first update the model |
| `xtask/src/commands/lint/**` | `cargo test -p xtask lint::` and `cargo xtask lint sweep-allows`; the PR runs Stale allows on all three hosts |
| `xtask/**` / `packaging/**` | unsigned `cargo xtask` package for that platform; the Build workflow is not part of `cargo xtask ci` |

## Other PR workflows

Not part of `ci.yml`, not in the default run:

- **Nix CI** (path-filtered): evaluate + format, then `nix build` the package on
  x86_64-linux and aarch64-linux. Local: the `nix fmt` / `nix flake check`
  commands above; a full `nix build ./packaging#openlogi` matches the build job
  on Linux. `nix fmt` takes no Flake argument, so it runs from `packaging/`.
- **devenv CI** (path-filtered): format `devenv.nix` and `devenv --no-tui shell -- true`.
- **Build**: unsigned installers on every PR. Run the matching `cargo xtask`
  package command only when the diff touches packaging.
  An unsigned build keeps Cargo's state on a Namespace cache volume per leg. Only an
  unstamped dispatch on master writes those volumes, so dispatch Build there to
  refresh them. A signed build must never read one: any PR can edit its `runs-on`
  label and commit any volume.
- **Build / Linux Flatpak**: gated behind the `needs: build` label like the rest
  of that matrix, so a PR touching `packaging/linux/flatpak/**` gets no feedback
  until someone labels it. Reproduce locally with
  `flatpak-builder --user --disable-rofiles-fuse --force-clean --repo=repo
  --default-branch=stable build packaging/linux/flatpak/org.openlogi.OpenLogi.yml`,
  and keep the build tree off `/tmp` if it is a tmpfs: the workspace needs well
  over 10 GB to compile inside the sandbox.
- **Stale allows** (weekly, and path-filtered to the sweep itself): removes each
  `#[allow]` in turn on Linux, Windows, and macOS, and fails on a lint that fires on
  none of them. Local: `cargo xtask lint sweep-allows` for this host, then
  `cargo xtask lint merge-allows <reports…>` over every host's report.

## When you add a CI job

1. Add a `Job` variant plus its `Spec` row (name, aliases, hosts, caveat) in
   `xtask/src/commands/ci/jobs.rs`, its steps in `ci/jobs/steps.rs`, and a row
   in the table above. `--list` renders itself from the `Spec` rows, so it
   needs no edit; `every_ci_yml_job_name_resolves` fails until the `Spec` row
   answers to the workflow's `name:`. The `Spec` row is also what decides the
   host skip — do not reach for `cfg!(target_os = …)` in a job's steps.
   If the new job's command is the same everywhere, add it to
   `ci_yml_runs_what_this_runner_runs` so a typo in either copy fails a test.
2. If it belongs in the host-OS pre-push gate, also update `openlogi:check` in
   `devenv.nix` and the Local gate above.
