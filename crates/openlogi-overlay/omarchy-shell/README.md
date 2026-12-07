# Omarchy Shell Actions Ring

This optional plugin presents the Actions Ring in Omarchy Shell. OpenLogi still owns the button assignment, slot configuration, haptics, and actions. The plugin displays one layer-shell window on the Hyprland output containing the cursor and leaves keyboard focus in the foreground application. Slots use OpenLogi’s action icons. Aim at a slot to preview its action name beside it, then release the held trigger or click the slot. Right-click or click outside the ring to dismiss it.

![Actions Ring with the Paste icon selected and its action preview visible](preview.png)

## Enable

1. With Omarchy Shell running, copy this directory to `~/.config/omarchy/plugins/openlogi.actions-ring/`. Run `omarchy plugin validate ~/.config/omarchy/plugins/openlogi.actions-ring` and `omarchy plugin enable openlogi.actions-ring`.
2. Start the current OpenLogi agent with `OPENLOGI_OMARCHY_ACTIONS_RING=1` in its environment. For the systemd user service, add `Environment=OPENLOGI_OMARCHY_ACTIONS_RING=1` in a `[Service]` drop-in and restart the agent. The agent's environment must include `XDG_RUNTIME_DIR` and `HYPRLAND_INSTANCE_SIGNATURE` from the desktop session.
3. Bind a device button to Actions Ring in OpenLogi. If the session is not using Hyprland, the plugin is unavailable, or it cannot show the ring in time, OpenLogi uses its bundled overlay.

When upgrading the integration, update this plugin directory and the OpenLogi overlay together.

Omarchy integration and the split between the shell and the device agent were inspired by Alan Frigo's [omarchy-openlogi](https://github.com/alanfrigo/omarchy-openlogi).

## Transport

Each invocation connects to `olog-ring.sock` alongside the current Hyprland instance's request socket. It sends one newline-terminated JSON presentation frame with the protocol version, pointer location, ring geometry, populated slots, and embedded SVG icons. Version 2 includes the original preview placement and translated action labels. Slot numbers are the eight directions clockwise from the top. The shell responds with `r` when the surface is visible, `0` to `7` on hover, `n` when no slot is aimed at, `A` to `H` on activation, or `c` on cancellation. The connection identifies the session. Closing it dismisses the surface. The presentation carries no executable action.
