# Omarchy Shell Actions Ring

This optional plugin presents the Actions Ring in Omarchy Shell. OpenLogi still owns the button assignment, slot configuration, haptics, and actions. The plugin displays one layer-shell window on the Hyprland output containing the cursor and leaves keyboard focus in the foreground application. Slot and cancel icons use OpenLogi’s embedded SVGs, drawn as vector paths at the output scale. SVGs with other drawing features use Qt’s SVG image renderer.

Aim in a slot's direction to preview its action. Hold the trigger, aim, then release to choose. Releasing within 250 ms of opening leaves the ring open for a left click. Both choosing methods work before or beyond the visible slot. Right-click to cancel, or choose the center or an empty sector.

![Actions Ring with the Paste icon selected and its action preview visible](preview.png)

## Enable

1. With Omarchy Shell running, copy this directory to `~/.config/omarchy/plugins/openlogi.actions-ring/`. Run `omarchy plugin validate ~/.config/omarchy/plugins/openlogi.actions-ring` and `omarchy plugin enable openlogi.actions-ring`.
2. Start OpenLogi after enabling the plugin. The agent needs `XDG_RUNTIME_DIR` and `HYPRLAND_INSTANCE_SIGNATURE` from the desktop session. OpenLogi identifies Omarchy and remembers the Shell renderer after a successful startup probe. If the plugin loads after OpenLogi starts, the next ring can establish the preference as soon as the plugin is available.
3. Bind a device button to Actions Ring in OpenLogi. When the plugin cannot show the ring, OpenLogi uses its bundled overlay.

See the [configuration guide](../../../docs/CONFIGURATION.md#omarchy-shell-actions-ring) for the saved preference and manual overrides.

When upgrading the integration, update this plugin directory and the OpenLogi overlay together.

Omarchy integration and the split between the shell and the device agent were inspired by Alan Frigo's [omarchy-openlogi](https://github.com/alanfrigo/omarchy-openlogi).

### Disable the Hyprland fade for the ring

On Omarchy installations using Hyprland's Lua configuration, add this rule to
`~/.config/hypr/looknfeel.lua` to skip the compositor fade for the Shell ring.
Apply it with `hyprctl reload config-only`.

```lua
hl.layer_rule({
  name = "openlogi-actions-ring-no-animation",
  match = { namespace = "^openlogi-omarchy-actions-ring$" },
  no_anim = true,
  animation = "none",
})
```

## Transport

On startup, automatic discovery sends a frame such as `{"version":2,"probe":true}` followed by a newline. The plugin replies with `p` and closes the connection without mapping a layer or changing the current session.

Each invocation connects to `olog-ring.sock` alongside the current Hyprland instance's request socket. It sends one newline-terminated JSON presentation frame with the protocol version, pointer location, ring geometry, populated slots, and embedded SVG icons. Version 2 includes the original preview placement and translated action labels. Slot numbers are the eight directions clockwise from the top. The shell responds with `r` when the surface is visible, `0` to `7` on hover, `n` when no slot is aimed at, `A` to `H` on activation, or `c` on cancellation. The connection identifies the session. Closing it dismisses the surface. The presentation carries no executable action.

## Verify

From this directory, run `node --test tests/*.test.mjs` for session, configuration-link, and vector glyph coverage.

The Wayland test requires Python 3.11+, Sway, Quickshell, the Omarchy Shell Commons directory, a C compiler, `pkg-config`, `wayland-scanner`, Wayland client development files, and the wlr virtual-pointer protocol XML. Run:

```sh
python3 tests/scaled_layout.py /path/to/wlr-virtual-pointer-unstable-v1.xml
```

The test starts a separate headless compositor at 125% scale and opens a Large ring at the edge of a 400×400 logical output. It aims before and beyond each of the eight slots, verifies that returning to the center clears the selection, and clicks beyond each slot to activate it by direction. Use `--scale 2.0` for a 200% output and `--commons` if Omarchy Shell is installed outside `/usr/share/omarchy/shell/Commons`.
