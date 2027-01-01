# openlogi-desktop — the settings app

The GPUI + gpui-component window users actually open: device gallery, per-device
panels, Settings, pairing. It is one of three processes in the bundle and the
only one with a settings UI.

This file is the crate's contract and map, and the [GUI rules](#gui-rules) for all
three GPUI crates. Workspace standards and checks are in the root
[`AGENTS.md`](../../AGENTS.md).

## The hard contract: this crate never touches a device

`openlogi-desktop` is a **pure IPC client**. The agent owns the input hook and
every byte of HID++ I/O; this crate reads and writes device state only by
calling the agent over tarpc.

When a panel needs a device value the app cannot currently see, the fix is a new
call in `openlogi-ipc` plus a handler in `openlogi-agent`/`openlogi-agent-core`
— never an `openlogi-hid` call from here, and never a "just this once" direct
read. Wire changes are append-only and versioned; see
[`crates/openlogi-ipc/AGENTS.md`](../openlogi-ipc/AGENTS.md).

Two more things this crate is not:

- **Not the overlay's parent.** `openlogi-overlay` is a *sibling* process. It
  links `openlogi-ui`, never this crate. Anything both frontends need moves into
  `openlogi-ui`; evaluate dependencies there against both consumers.
- **Not a home for shared presentation.** Shared icons, colors, and locale
  catalogs live in `openlogi-ui`. Pure ring geometry and locale negotiation live
  in `openlogi-core`. What only the settings app draws stays here.

## Map of `src/`

| Path | What lives there |
|---|---|
| `main.rs` | Process bootstrap **only** — logging, single-instance guard, config, locale, the IPC client, then `gpui::run`. It also defines the `tr!` macro above the `mod` declarations, which is why every submodule gets `tr!` without an import (textual macro scope). |
| `runtime.rs` | Everything the app does that isn't a render: one task, one `select!` arm per source that can change long-lived state (agent updates, camera scan, asset commands, finished downloads, `openlogi://` deeplinks). |
| `app.rs`, `app/` | The main window's shell — home gallery, device detail, menu bar, status line, deeplink handling. |
| `windows.rs`, `windows/` | The windows themselves plus the registry that keeps each a singleton. About and Updates are **pages inside Settings**, not windows of their own. |
| `features/` | One module per device-feature panel: `mouse`, `pointer`, `keyboard`, `lighting`, `camera`, `action_ring`, `profiles` — plus `binding_editor`, the binding-editor chrome the mouse, keyboard, profile and Actions Ring editors share. |
| `state.rs`, `state/` | `AppState`, the GPUI global every view reads. Anything two views share belongs here; per-component scratch (hover index, open popover) stays in the owning entity. |
| `services/` | Infrastructure, not UI: the IPC client, asset resolution and download, device reads, diagnostics, i18n. |
| `ui/` | Shared components and the hand-painted `Palette` (`theme.rs`). |
| `platform/` | OS integration — app icon, OS facts, updater. |
| `app_assets.rs` | The GPUI asset source, composed in order: embedded logo → `openlogi-ui`'s `action-icons/` → gpui-component's bundled lucide set. A new icon path that resolves nowhere renders blank rather than failing to build. |

## GUI rules

These rules cover `openlogi-desktop`, `openlogi-ui`, and `openlogi-overlay`.

### Skills

- Load [`gpui-kit`](../../.agents/skills/external/gpui-kit/SKILL.md) for GPUI implementation and review.
- Load [`gpui-kit-design-guides`](../../.agents/skills/external/gpui-kit-design-guides/SKILL.md)
  before layout, styling, interaction, copy, or design review.
- Follow their Coding Guides and Design Guides as the default practice. Prefer
  those guides over conflicting reference examples or existing OpenLogi patterns.
  The constraints below cover only OpenLogi integration; do not duplicate general
  GPUI rules here.

### OpenLogi constraints

- **Process ownership:** desktop and overlay are IPC clients; the agent owns HID
  and input I/O. The overlay must not depend on `openlogi-desktop`. Put shared
  presentation in `openlogi-ui`; keep desktop-only widgets and assets in desktop.
  Evaluate shared dependencies against both consumers.
- **Dependency compatibility:** use `Cargo.toml` and `Cargo.lock` to verify API
  signatures, imports, and test support. Desktop depends on the umbrella `gpui-kit`
  crate and names it `gpui` (`extern crate gpui_kit as gpui`); import the layers
  from `gpui_kit::component` and `gpui_kit::base`. `openlogi-ui` and the overlay
  depend on plain `gpui`. Keep `gpui` and `gpui_platform` on the release that the
  pinned `gpui-kit` revision uses, so `Cargo.lock` has one `gpui` package.
- **Device state:** route settings through `AppState`, not direct `Config` writes.
  Use measured or last-good `Capabilities` for hardware features. Extend `tabs_for`
  for panel selection, including device-kind presentation and offline fallbacks.
  When a device image has Logi metadata, do not invent missing button markers.
- **Setting scope:** a device page holds that device's settings; app-wide values
  live in Settings and are the default. Do not put an app-wide control on a
  device page. To let a device override one, store `Option<T>` on `DeviceConfig`
  and resolve it in one `Config` accessor, as `thumbwheel_sensitivity` does;
  committing the app-wide value clears the override. When a device differs,
  show the app-wide value and a reset on its page, and how many devices
  override it in Settings. If the agent cannot apply the value per device, the
  page says which device it follows.
- **Presentation owners:** use desktop's `ui::components` and `ui::theme` for
  existing screens. `control_button`, `control_input`, and `control_select` apply
  `CONTROL_H` (30 px); `Palette` and the component theme must agree on `ThemeMode`.
  Adopt upstream improvements in these owners rather than patching each call site.
  Shared SVGs use `openlogi-ui/action-icons/` and its `ActionIcons` asset source;
  keep shared paths such as `RING_CANCEL_ICON` identical in the preview and overlay.
- **Live language changes:** follow [the i18n rules](../openlogi-ui/AGENTS.md#i18n-rust-i18n--crowdin).
  Each localized binary generates its own backend for `openlogi-ui/locales/`. Use
  `localize_placeholder` for cached input placeholders and
  `StateEvent::LanguageChanged` for other cached text. Run menu/window effects after
  `AppState` updates or defer them to avoid re-entry.

### Verify

Load [testing-openlogi-ui](../../.agents/skills/testing-openlogi-ui/SKILL.md) for
focused GPUI tests, the dev bundle, mock agent, and component gallery. Use the root
[AGENTS.md](../../AGENTS.md) for required checks; do not substitute upstream
`script/check-ai` or starter-package commands. Exercise representative affected states,
inspect fresh screenshots for visible changes, and report untested OS or hardware
states. Update the gallery when a reusable component changes.

## Running and verifying

- `cargo run -p openlogi-desktop` — a cargo runner wraps the build into
  `target/dev/OpenLogi.app` with the identity, helpers and plist tables
  packaging uses. **`cargo build` does not refresh that bundle**, and a second
  instance exits on the singleton lock: quit the running app and re-`run` before
  judging a UI change "not applied".
- The window shows only the empty state unless an agent is running. With no
  hardware, `cargo run -p openlogi-agent --bin openlogi-agent-mock` serves a
  scripted inventory.
- `OPENLOGI_COMPONENT_GALLERY=1` on a debug build opens `ui/gallery.rs` instead
  of the app — every shared component rendered without app state. **When you
  change a reusable component, update its gallery entry in the same commit**;
  the gallery is not covered by tests and silently drifts from production
  otherwise.
- The macOS build needs full Xcode for GPUI's Metal shaders. devenv sets the
  environment when Xcode is present (`direnv reload` if the shader compile
  fails).

## Build inputs that are not source

- `build.rs` asks `cargo metadata` where gpui-component's source actually sits
  and copies its `themes/` into `OUT_DIR`, because the compiled crate does not
  ship them. **Do not vendor copies of those themes into this repo.**
  `OPENLOGI_THEMES_DIR` overrides the lookup.
- `themes/openlogi.json` is the app's own theme, layered on that upstream set.
- `bundle/` holds `OpenLogi.entitlements` and one `Info.plist` per bundled
  binary (`desktop-dev`, `agent-release`, `overlay-release`). `cargo xtask`
  packaging reads them; they are the app's macOS identity, not decoration —
  changing one changes what TCC sees. See
  [`xtask/AGENTS.md`](../../xtask/AGENTS.md).

## Related rules

| When you touch | Read |
|---|---|
| `services/i18n.rs`, any user-facing string | [`crates/openlogi-ui/AGENTS.md`](../openlogi-ui/AGENTS.md) |
| anything crossing the agent boundary | [`crates/openlogi-ipc/AGENTS.md`](../openlogi-ipc/AGENTS.md) |
| `platform/**` or any macOS FFI | [`.agents/skills/openlogi-macos-ffi/SKILL.md`](../../.agents/skills/openlogi-macos-ffi/SKILL.md) |
| a permission symptom or the bundle identity | [`.agents/skills/openlogi-macos-permissions/SKILL.md`](../../.agents/skills/openlogi-macos-permissions/SKILL.md) |
