# Configuration

OpenLogi stores settings as plain TOML. The GUI and agent read the same file:

- macOS and Linux: `$XDG_CONFIG_HOME/openlogi/config.toml` (normally
  `~/.config/openlogi/config.toml`)
- Windows: `%USERPROFILE%\.config\openlogi\config.toml`

Alongside `config.toml`, the settings window saves its last normal position and
size to `window-state.json` (macOS, Windows, and Linux X11; clamped to the
matching or primary display's work area, while maximized/fullscreen windows
keep the last normal frame). On GNOME Wayland, the companion extension stores
that placement in `gnome-window-state.json`.

The complete, tested example is [config.example.toml](config.example.toml).
Copy only the sections you need and replace its example physical device keys
with keys already written by OpenLogi for your devices.

## Editing and recovery

The GUI writes atomically and keeps `config.toml.backup.1` through
`config.toml.backup.5`. Existing comments and formatting are retained when the
GUI updates known fields.

Device settings follow the physical device across its recorded connections. Conflicting DPI, SmartShift, lighting, or wheel-resolution values from legacy entries remain as per-connection overrides. Saving one of these settings, or scroll inversion, in the GUI, tray, or CLI updates the device default and clears only the current connection's override of that setting. Other connections keep their overrides. A legacy scroll-inversion opt-in becomes a device default so it also applies on newly discovered connections.

When `config.toml` is a symbolic link, saves update its target and preserve
the link. A missing target and its parent directories are created. Backups stay
beside the configured `config.toml`, while a persistent `.lock` file stays beside
the target so different links to the same file share the writer lock.

The schema is strict: misspelled, obsolete, and out-of-range fields stop the
config from loading instead of silently selecting a default or disappearing on
the next save. The GUI then opens in read-only mode and shows the exact TOML
error. Fix the file and relaunch OpenLogi.

If the file changes in an editor while the GUI is open, the next GUI save is
refused rather than overwriting the external edit. Relaunch to load that
revision. Opening the GUI also tells the resident agent to reload the current
file, so hand edits and runtime behavior converge immediately.

On macOS, a change made from the menu-bar menu is saved by the agent, the way
`openlogi api --save` saves: an online device takes the change first, so a
value it refuses is never saved, and the file is saved only while it is still
at the revision the agent read. When another writer saved in between, nothing
is saved and the device's submenu says so; choose the change again. The agent
then reloads the file, and an open GUI picks up the change without a relaunch.
A sleeping mouse's DPI preset and wheel mode, and whether OpenLogi manages a
device, are saved and applied when the device reconnects; the other menu
controls need the device online. The backlight and sidetone stay on the device
and are not saved. The sidetone submenu offers fixed steps; a level the app set
between them, such as 40%, shows checked in its place but greyed out, because
choosing the level the headset already holds would change nothing.

Schema versions newer than the running build are rejected before their fields
are parsed. v1 binding maps and the v2–v3 gesture-owner layout migrate on load.
The v3 physical-device-key transition cannot safely assign older model-scoped
device settings when two identical devices exist, so v2 model-key entries must
be copied manually to the generated physical keys. Pre-v7 thumb-wheel scroll
pairs on the old defaults are migrated in both device and per-application
profiles so they keep their native direction. v9 adds the `[apps]` alias table;
v8 files load unchanged.
v10 adds the per-device `disabled_keys` policy. Older readers reject a v10
header before parsing its fields. A v9 file without the policy still loads.
v11 adds the `[flow]` section. Older readers reject a v11 header before
parsing its fields. A v10 file without the section loads with Flow disabled.
v12 adds `clipboard` to `[flow]`. A v11 file without it loads with clipboard
sync on.
v12 also adds the microphone indicator settings. A v11 file without them loads
with the indicator off.
v13 adds drag-hold bindings on `Back` and `Forward`. v12 files load unchanged.
v14 adds the MX Creative Keypad's per-device `key_display_brightness`,
`key_faces`, `per_app_key_faces` and `live_keys`. Older readers reject a v14
header before parsing its fields. A v13 file loads with all four unset.

## Shape

`schema_version` is required and currently `14`. `selected_device` is an
optional physical device key.

`[app_settings]` contains application-wide preferences:

- startup, update, input-capture, and asset-download toggles
- `show_in_menu_bar` controls the macOS menu-bar icon and the Windows tray icon.
  On macOS, if the icon stays enabled but has no host window, OpenLogi can offer
  to recreate it once. Click **Open Menu Bar Settings…** to check the OpenLogi
  switch without dismissing the alert. Return to the alert and click **Try again**.
  OpenLogi never changes the system setting. To retry later,
  turn **Show in menu bar** off and back on in OpenLogi.
- `asset_source`: `automatic`, `openlogi`, `cloudflare`, or `fastly`
- `language`, `appearance`, `device_view_mode` (`grid`, `list`, or `carousel`),
  optional theme names, and optional UI radius
- `smooth_scroll` toggles finite animation for traditional mouse-wheel input. With it
  off, a diverted horizontal thumb wheel still scrolls as a phased gesture (ended after
  120 ms idle) so apps that reveal content on horizontal swipes, like Messages, react;
  vertical wheel output stays a plain wheel. A mouse whose `smooth_wheel` is on
  eases its main wheel either way
- `vertical_scroll_sensitivity`, from `1` through `100` (`14` is 1×);
  continuous trackpad input remains native
- `thumbwheel_sensitivity`, from `1` through `100` (`14` is 1×)
- `[app_settings.momentum_scrolling]` (off by default) is momentum scrolling
  for every mouse whose `smooth_wheel` is on; a device's own
  `momentum_scrolling` table overrides it. When SmartShift lets the wheel
  spin freely, the page glides off at the speed it was spun, slows along the
  chosen shape, and stops the moment a finger stops the wheel. Ratchet scrolling
  keeps its steps. A glide's speed is `(1 − t/T)^p` of its start speed over
  `T = τ·(p + 1)`, so every shape covers start speed × τ. On Windows, the curve
  boosts incoming wheel reports and the page keeps moving while those reports
  arrive, even after the curve ends. Each value is clamped into its range when
  the agent reads it:
  - `enabled` (default `false`)
  - `pixels_per_notch`, `10` through `60` (default `28`): reference pixels per
    wheel notch, for ratchet steps and for the speed a spin launches the glide
    at. macOS posts pixels; Windows and Linux scale native wheel ticks against
    the default
  - `glide_shape`: `sharp` (`p` ½), `linear` (1), `smooth` (2, default) or
    `floaty` (4)
  - `max_glide_speed`, `2000` through `15000` px/s (default `8000`): the fastest
    one spin glides
  - `glide_ms`, `150` through `1200` (default `400`): the glide's time constant
    τ
  - `repeat_boost`, `100` through `200` percent (default `135`): spinning again
    while the page still glides, or soon after it stopped, the same way,
    multiplies the glide by this much each time, up to 3× past
    `max_glide_speed`; `100` turns it off
- `mouse_profile_target`: `pointer` (default, including existing configs that
  omit this preference) or `focused`. Mouse button profiles follow the window
  under the pointer; the desktop uses the global bindings. Keyboard profiles
  continue to follow the focused application. Pointer targeting is supported
  on macOS, Windows, and X11; unsupported sessions such as Wayland use the
  focused application, and so does a pointer over a surface OpenLogi cannot
  identify, such as a system overlay, or a lookup that fails. An unidentified
  surface uses the focused application's profile rather than the desktop's;
  with no focused application there is no such profile and the global bindings
  apply, as in focused mode. OpenLogi never activates a background window to
  send a shortcut. Over an identified window or the desktop, a button that the
  focused application binds the same way produces its keystrokes or runs its
  workflow as focused mode does, in the focused application; a global hotkey
  therefore works anywhere. A button that the hovered target binds
  differently, through a per-app profile on either side, produces keystrokes
  or runs workflows only while the hovered window is focused, and is skipped
  otherwise. Global actions such as desktop switching can run without changing
  application focus.
- `low_battery_notifications` (default `true`): the agent shows a notice at the
  bottom of the screen when a connected device's battery runs low. Low means
  20% or less while the device is not charging, or a low or critical level from
  a device that reports no percentage. Each discharge is announced once. The
  device is announced again only after it charges, reads 30% or more, or
  reports a good or full level. A notice closes after 8 seconds or when it is
  clicked. With the setting off the agent posts no notice, but it still notes
  when a device charges, so the next discharge is announced once the setting
  is back on. A notice already on screen still closes on its own.
- `lock_key_notifications` (default `true`): when a keyboard with the HID++
  `LockKeyState` feature (`0x4220`) reports Caps Lock turning on or off, the
  agent shows an indicator at the bottom of the primary display for 1.5
  seconds. On Windows and Linux it does the same for Num Lock and Scroll Lock.
  macOS gives those two keys no meaning, so they show nothing there. A change
  replaces the one on screen. The state a keyboard reports when it connects is
  not announced. With the setting off the agent shows nothing, and an indicator
  already on screen still closes on its own. Fn Lock is not shown. The keyboard
  backlight indicator opens in the same place. While a low-battery notice is
  showing on that display, both open above it, and a notice that appears later
  closes them. On Wayland the compositor picks the display, and one without
  layer-shell support picks the position too.
- `microphone_mute_indicator` (default `false`, macOS only): show a badge while
  the default input's Core Audio master mute property reports muted.
  `microphone_indicator_show_text` (default `true`) includes the label; set it
  to `false` for an icon-only badge. `microphone_indicator_position` defaults
  to `top_right` and also accepts `top_left`, `top_center`, `middle_left`,
  `middle_right`, `bottom_left`, `bottom_center`, and `bottom_right`. The badge
  appears on each display. An app's own software mute may not change this
  property, and an unreadable property hides the badge.
- `animate_desktop_switch` (default `true`, macOS only): Previous Desktop and
  Next Desktop slide to the neighbouring Space. The agent types the "Move left
  a space" or "Move right a space" shortcut from System Settings → Keyboard →
  Keyboard Shortcuts → Mission Control, so the Dock plays the slide it plays
  for the keyboard. When that shortcut is off, the agent posts the slide the
  way a three-finger swipe does: 20 frames, one every 16.6 ms, and each moving
  frame covers 15% of the distance left; the Dock finishes the slide. That
  action returns when the last frame is posted, about 315 ms later. With the
  setting off, the agent posts two frames and the Dock changes Space at once.
  A change applies from the next switch. Windows and Linux ignore the setting.

`[devices."<physical-key>"]` contains per-device state. Receiver keys look like
`receiver:<receiver-id>:slot:<number>`; direct, raw-HID, and camera devices use
other generated keys. Do not substitute a model id such as `2b042`.

Direct peripherals keyed as `unit:<hex>` or `serial:<s>` follow the usual
schema-5 rule: the HID++ serial from `0x0003` wins when present. When it does
not, a non-zero HID++ unit id keeps the `unit:` entry you already have.
OpenLogi only copies the host transport's stable serial (Bluetooth address,
USB descriptor serial, and similar) into the inventory identity when the unit
id is all zero, so reconnects that used to mint a new `unit:` key each time can
settle on one `serial:` key instead. Moving settings between machines still
requires the same identity the file already uses; hand-editing route-only keys
does not rename an existing `unit:` block to `serial:`.

A camera without a USB serial has no unique port-stable identity. Its
`custom_name` key therefore follows the OS capture id so two same-model cameras
remain distinguishable; moving it to another USB port may require naming it
again.

Two identical Litra lights that report no serial number are listed separately, but
their settings are not saved: the operating system's device node is all that tells
them apart, and it can change when a light is plugged in again.

On Windows, releases up to 0.9.2-beta.332 could save one USB device many times,
each under a different one-character serial number such as `serial:m`. OpenLogi
drops those entries when it loads the file, unless an entry holds a setting you
made.

Common device fields are:

- `custom_name`, `enabled`, `dpi`, `dpi_presets`, thumb-wheel sensitivity,
  scroll inversion, and scroll resolution
- `smooth_wheel` for mice with a HID++ `0x2121` wheel: `true` smooths that
  mouse's main wheel in software, as Logi Options+ "Smooth scrolling" does,
  whatever `smooth_scroll` says. The agent switches the wheel to diverted
  reporting and posts eased scrolling for each report, applying the mouse's
  scroll inversion and `vertical_scroll_sensitivity`. While it is on,
  `scroll_resolution` only sets how finely the wheel reports: each report is
  converted back to notches, so a notch scrolls the same distance at either
  resolution, and `vertical_scroll_sensitivity` is what makes it faster. It
  needs the input access the mouse hook needs (Accessibility on macOS) and
  `capture_mouse_events` on; without them the wheel stays native. The agent
  hands the wheel back to native reporting when the switch goes off, the mouse
  is disabled, or the agent exits. If the agent crashes first, the wheel does
  not scroll until the agent runs again (the launch-at-login service restarts
  it) or the mouse reconnects, which drops the diversion. The desktop's
  Scrolling card offers it as **Smooth wheel** when the current connection has
  `0x2121`; a smooth wheel turned on over another connection can still be turned
  off there. Absent or `false` leaves the wheel native
- `momentum_scrolling`: this mouse's own momentum scrolling, the same keys as
  `[app_settings.momentum_scrolling]`. Absent, the mouse follows the app-wide
  table. The desktop's Pointer tab writes it, and removes it when the mouse is
  set back to the Settings › General value
- `bindings`: a button maps to one action, an independent short/long action
  pair, or a gesture-direction map.
  `Thumbwheel` is the thumb wheel's capacitive tap, bindable from the wheel's
  entry in the Buttons panel alongside its rotation preset; it stays inert
  (`None`) by default, because the wheel reports taps from incidental thumb
  contact as well as from deliberate ones.
  `ThumbwheelScrollUp` and `ThumbwheelScrollDown` are the thumb wheel's two
  directions and take any one-shot action each, e.g.
  `ThumbwheelScrollUp = { CustomShortcut = "Tab" }`; a turn past the
  sensitivity threshold fires it once. In the desktop's Buttons tab, the thumb
  wheel's picker offers the pairs as presets, and its **Custom** section binds
  one direction at a time: pick **Thumb Wheel Up** or **Thumb Wheel Down**,
  then an action. In an app profile the pick is that app's override of that
  direction only; the other direction keeps inheriting the default profile.
  Actions that last as long as a press (**DPI Shift**, **G-Shift**, a held
  shortcut) are not offered there, because a wheel turn has no release.
  Keyboard keys are named by their HID++ `0x1b04` control: a catalog name such
  as `KeyScreenCapture`, `KeyCalculator` or `KeyLock`, or `control:0x<cid>` for
  any control `openlogi diag controls` reports as divertable. A bound key is
  diverted to OpenLogi while the agent runs; an unbound key keeps its firmware
  function. An explicit `None` action instead diverts and suppresses the key;
  it is **not** the same as removing the entry. In the Keys panel, **Native
  function** removes the device-default assignment. **Use the default profile**
  in an app scope removes only that app's override and inherits the device
  default, which may itself be assigned. **Do Nothing** keeps an explicit `None`.
  The selected row shows the assignment in the scope being edited, not the
  inherited action. For example, when an app inherits **Copy**, only **Use the
  default profile** is selected. Choosing **Copy** creates an explicit app
  override even though the effective action is unchanged; choosing **Copy**
  again or **Use the default profile** removes that override. The keyboard
  illustration continues to show the effective action, including inheritance.
  To undo an older GUI's Native selection that saved `None`, select Native again;
  existing `None` entries are not migrated because they may be intentional.
  Naming one control under both spellings in the same table is an error, not a merge
- `per_app_bindings`: sparse action overlays keyed by macOS bundle id (or the
  exact executable path for applications without a bundle id), Linux application
  id, exact lower-cased Windows executable path, or `exe:<filename>.exe`. macOS
  paths retain their original spelling and case. The Buttons panel edits these
  under its Profile selector. After bringing an application to the foreground,
  choose it from Recent applications to use the identifier the agent observed.
  Identifiers differ between platforms, so a profile keyed by one of them does
  not match on another. Key the profile `app:<alias>` instead to share it
  across platforms (see [Application aliases](#application-aliases)). On Linux,
  X11, XWayland, GNOME, and KDE Plasma all report `WM_CLASS` (Plasma reads
  KWin's `resourceClass`). GNOME needs its
  [companion extension](../crates/openlogi-hook/gnome-shell-extension/README.md).
  KDE Plasma needs the
  [companion KWin script](../crates/openlogi-hook/kwin-script/README.md); without
  it, and on any other Wayland compositor, only XWayland windows match and a
  native Wayland window has no per-app profile. wlroots compositors (sway,
  Hyprland) report the xdg-shell `app_id` instead, which does not match a
  `WM_CLASS` key. An overlay holds one action per button; gesture-direction
  maps live in `bindings`
- `gshift_bindings` for G-series mice: the G-Shift layer, one action per
  button, for example `G7 = "Copy"`. While a button bound to `GShift` is held,
  a button in this layer runs its layer action; a button the layer leaves out
  keeps its normal binding
- `onboard_memory` for G-series mice with HID++ `0x8100` onboard profiles:
  `"off"` puts the mouse in host mode. When OpenLogi knows the mouse's button
  layout, host mode hands OpenLogi its buttons, DPI and report rate. Without a
  known layout, host mode sets only DPI and report rate; onboard profile and DPI
  buttons stay inactive. `{ profile = <n> }` selects onboard profile `<n>` (from 1), and
  the mouse uses the buttons and DPI levels stored in that profile. When the
  field is absent, the agent selects host mode only if a setting needs it: a
  `report_rate`, a G-Shift binding, or a remapped button that the mouse
  reports only in host mode. Otherwise the agent leaves the onboard mode alone
- `action_ring`: default and complete per-application eight-slot layouts;
  `action_ring.per_app` takes the same selectors as `per_app_bindings`,
  including the Windows `exe:<filename>` fallback and `app:<alias>` keys
- `lighting`: `enabled`, `color` as `"RRGGBB"`, and `brightness` from 0 to 100.
  The Lighting tab sets `color` from its nine presets or from the custom-color
  control after them, which opens a color picker with a palette, sliders and a
  hex field. A palette pick applies at once, a slider drag when you let go of
  the slider, and a typed hex value on Enter, when the picker closes, or when
  you leave the hex field
- `smartshift` and camera controls / profiles
- `camera_stream_mode`: the live preview's mode, a table of `width`, `height`
  (pixels) and `fps`. All three are required and must be positive, or the file
  does not load. Without the table, or when the camera no longer offers that
  mode, the preview opens at the camera's default, the mode nearest 720p at
  30 fps.
  It shapes only the stream OpenLogi's own preview opens — resolution and frame
  rate are negotiated per stream, so other applications are not affected — and
  profiles neither save nor apply it. The Camera tab offers it as **Resolution**
  and **Frame rate** dropdowns. A camera lists only the modes its USB link can
  carry, so on macOS and Windows the tab also says when a camera is on a slower
  link than it supports (for example a USB 3 camera on a USB 2 port, hub, or
  cable), which is when the list is shorter than the camera can offer
- on Windows, the Camera tab also offers **Anti-flicker** (powerline frequency,
  typically 50 Hz or 60 Hz) and **Low light compensation** for UVC webcams the
  DirectShow stack exposes. Low light compensation has no factory default from
  the driver; **Reset** uses the value read when the page opened. A batched save
  that turns an auto mode on keeps that auto mode on each value write, so a
  profile or reset does not silently drop Auto on focus, exposure, or white
  balance
- on a digital pan/tilt camera such as the StreamCam, the Camera tab locks
  **Pan** and **Tilt** while **Zoom** is at its minimum, and says so under the
  Lens group. They move a crop window that fills the whole sensor at minimum
  zoom, so a change there would be stored without moving the picture, which
  would jump once zoom went up. Zooming in unlocks them. Only models confirmed
  on real hardware to pan digitally are locked; any other camera, a motorised
  PTZ camera (PTZ Pro, Rally) among them, keeps Pan and Tilt at every zoom.
  An unlisted digital camera therefore still takes a pan at minimum zoom that
  only shows once zoom goes up
- standalone `light`: the agent writes it when the light connects, when a save
  changes it, and, with `auto_camera` on, when camera use starts or stops.
  Saving another setting leaves a change made with the light's own buttons in
  place. On a light the agent reaches over HID++ `0x1990`, a change made with
  its buttons or by another program also replaces the saved value while the
  agent runs, so a reconnect writes the new value back, as in Logi Options+.
  The agent publishes the change to clients and keeps it until a save or a
  write from OpenLogi sets that control; a write that fails leaves it, unless
  a reload during the write replaced it. The desktop app saves the change
  as the light's setting. While one of its own
  writes to that light is in flight, it waits for the write to settle and
  saves only what the agent still reports. It writes each control it changes
  before it saves it, so its save of a value the light reported earlier leaves
  a newer change made on the light in place. A control set without a write, as
  on an offline light, replaces the change. A hand edit of this file, or an
  edit with the CLI, is a new choice, even when it matches an earlier change
  on the light. That holds as well for a hand edit made after a save of the
  app and before the agent reloads that save: the agent finds the file
  changed since the save. With `auto_camera` on, a power change on the light
  is a manual choice until the next camera transition, like the power switch
  in the settings app
- `host_switch_targets` for keyboards with Easy-Switch keys (HID++ `0x1814`):
  the config keys of the mice and other devices that move with the keyboard
  when it switches hosts. The desktop app edits the list from the keyboard's
  Device tab (**Switch together**). A switch that cannot start within five
  seconds, for example because a device of the group is asleep, is dropped.
  A linked device moves to its slot whose host name
  (HID++ `0x1815`) matches the keyboard's new slot, and otherwise to the slot
  with the same number. The agent also writes the linked device's `0x1814`
  cookies, so that Logi Options+ on the keyboard's other hosts moves the same
  devices. It does not replace a cookie that names another keyboard. Removing
  a link clears the keyboard's cookie. When the device is offline or the clear
  fails, the agent clears it when the device is next online, unless the agent
  restarts first. A disabled device gets no cookie writes. When it is enabled
  again, the agent writes the cookie changes that it skipped. The agent
  remembers each keyboard's cookie while it runs, so it can also write or
  clear a link when the keyboard is asleep or its receiver is unplugged. After
  a restart, the agent knows the cookie again once the keyboard reports it
- `fn_lock` for compatible keyboards
- `disabled_keys` for keyboards with HID++ `0x4521`: the keys the keyboard
  suppresses in hardware (see [Disabled keys](#disabled-keys)). Absent leaves
  the setting unmanaged; an explicit empty array enables all supported known
  keys
- `keep_os_layout` for keyboards whose key layout software can set (HID++
  `0x4531`): absent or `true` keeps the layout on the host OS, as Logi Options+
  does; `false` leaves the keyboard's layout to its own shortcuts
- `report_rate` for mice with an adjustable report rate (HID++ `0x8060` or
  `0x8061`), in hertz. The agent writes it when the mouse reconnects over a
  connection that offers that rate; absent leaves the mouse's own rate
- `pointer_speed` for mice that scale their own pointer motion instead of
  adjustable DPI (HID++ `0x2205`, for example the MX Ergo and the M590), in
  1/256 steps: `256` is 1×, and the value must be in `32..=768` (0.125× to
  3×), the range Logi Options+ writes. The agent writes it when the mouse
  connects; absent leaves the mouse's own speed. The desktop app sets it with
  the Pointer speed slider, where 50 % is 1×
- `force_sensing` for devices with a force-sensing button whose press force
  software can change (HID++ `0x19c0`, the MX Master 4's Haptic Sense Panel),
  as a raw device value with no unit: lower is a lighter press. The range
  differs from unit to unit (one MX Master 4 reports `4071..=6768` with a
  default of `5089`), so the agent clamps the value into the range the device
  reports, then writes it when the device connects; absent leaves the device's
  own force, and the agent never writes one. The desktop app sets it with the
  Press force slider in the Haptic Sense Panel's inspector on the mouse page,
  which saves the force the device reads back
- `g_key_owner` for G-series keyboards with HID++ `0x8010` G-keys:
  `"openlogi"` hands the whole G1–G5 row to OpenLogi, so every G-key runs its
  binding and an unbound one does nothing; absent or `"keyboard"` leaves the
  keyboard's onboard actions. While it is on, `gaming_key_mode` says what the
  keys above the row do. `"profiles"` (the default) makes M1–M3 switch G1–G5
  between three sets of bindings, starting on M1 whenever capture starts, and
  leaves MR recording macros on the keyboard. `"nine_buttons"` makes G1–G5,
  M1–M3 and MR nine keys with a binding each, where G1–G5 use their M1
  bindings. G-key bindings live in the device's `bindings` as `KeyG1` …
  `KeyG5` for M1 and `M2:KeyG1` … `M3:KeyG5` for the later profiles; M1–M3
  and MR are `KeyM1` … `KeyM3` and `KeyMR`. Changing the mode keeps them all.
  `g_key_profile_names` optionally names the profiles (`M2 = "Work"`); the
  names only label them in the desktop app
- `identity` and `disabled_gestures`, which are application-managed metadata

`[keyboard.bindings]` contains global key triggers such as `f1` or
`shift+command+f5`. Supported trigger modifiers are `shift`, `control`,
`option`, and `command`; aliases such as `ctrl`, `alt`, and `cmd` are accepted.
On Linux, these bindings fire only for keys that reach an input node the
agent grabs. That is a Logitech node that also reports a pointer, such as a
Lightspeed receiver carrying its keyboard and mouse together. A keyboard on its
own node passes its keys through unbound. The modifiers a trigger
needs are read from the same node, so a Ctrl held on another keyboard does not
count.

Which keys the desktop app's Keys tab lists depends on the keyboard. When the
keyboard's image pack marks its special keys by HID++ control, as for the MX
Keys S, K400 Plus, K600 and K830, the tab lists those keys and stores each
binding in that device's `bindings`. For other keyboards it lists Esc and the
F-row and stores the bindings in `[keyboard.bindings]`, for every keyboard. A
global binding still applies on a keyboard whose tab does not list the key. To
change it, edit this file or use the Keys tab of a keyboard that lists the
F-row.

### Disabled keys

The Device tab shows a **Disabled keys** card only when the device advertises
HID++ `0x4521`. It reads the supported mask from the keyboard and offers only
the supported keys: Caps Lock, Num Lock, Scroll Lock, Insert, and Windows /
Command (labelled for the host OS). A switch **on disables that key**. This is
a firmware setting, not key remapping: disabling Caps Lock also suppresses a
host-side action assigned to it, such as switching the input language.

For example, under an existing physical-device entry:

```toml
disabled_keys = ["caps_lock", "windows_command"]
```

The other accepted names are `num_lock`, `scroll_lock`, and `insert`. Removing
the field stops managing this setting; `disabled_keys = []` instead requests
that every supported known key be enabled. OpenLogi preserves advertised
disabled bits it does not recognise, rather than clearing firmware settings
outside these five controls.

Controls require an online device with a persistent identity, a writable
configuration, and a successful read. A change is written to the keyboard and
read back before the app saves the confirmed known keys and asks the agent to
reload. An error or timeout is not proof that the keyboard stayed unchanged:
the app discards its old value, reads again, and prevents further edits until
that read succeeds. **Retry** retries an exhausted read. An unconfirmed request
is never saved as the device's setting. **Save Retry** and **Reload Retry**
recover their respective persistence steps without repeating the hardware
write. Save Retry rereads the configuration to preserve external edits and
refreshes the app's settings and binding displays from that revision, even if
the subsequent save must be retried again.

Reload acceptance is tied to the saved file revision of each change, even when
several requests share one agent reload. Acceptance of a newer save does not
confirm an older one. If the file changed externally, the app refreshes it
without overwriting it, requests acceptance of that exact revision, and then
reads the keyboard again before editing resumes. This also covers another edit
between the agent's reload and the app's refresh. It applies to every keyboard,
including when Save Retry or a save of another setting finds the external edit.
A failed refresh or agent reload keeps editing blocked; **Reload Retry** resumes
this reconciliation. A device read alone cannot
resolve an unconfirmed file revision.

Recovery stays inside the device card, using the same status and retry controls
as other device settings. Messages follow the selected interface language;
technical read, write, and configuration errors are recorded in the app logs.
Switches and recovery actions retain identity per physical device, not per
translated label or connection route. Each switch's accessible name states the
disable action and the key.

The agent reapplies a managed device's configured policy on initial discovery,
reconnect, and wake, with bounded delayed confirmation attempts. If an
unconfirmed manual write may have changed hardware, it schedules restoration
of the latest confirmed choice (including a choice not yet saved by the app),
without overtaking a newer pending request. Once a restoring write is queued,
the agent moves the keyboard's published settings revision, so an open app reads
the keyboard again after that write. New configuration or a retired
connection invalidates obsolete work. Failed inventory scans do not count as
successful confirmation: they use bounded delayed retries, retaining pending
confirmation for the normal recovery scan after those retries are exhausted.
An unreachable keyboard cannot be guaranteed to accept a setting; reconnect
or wake starts a new lifecycle attempt.

Manual writes retain their setting turn, receiver lease, and transport turn
until each submitted native report completes, including discovery and readback
reports. Cancellation is checked before submitting the next report. A completed
write becomes the recovery baseline only when the requester consumes its
successful result; an unread result is still unconfirmed. Reads of this setting
queue behind already scheduled policy writes, including workers that have not
started running yet. Ordinary standalone reads still use bounded query timeouts.
A native driver operation that never completes can therefore keep subsequent
writes waiting; a requester timeout does not make it safe to release that turn.
A request cancelled before its first report leaves the queue at once and
releases the turns and lease it was waiting for.

When a receiver slot or a directly connected keyboard reports a different known
unit ID or serial, the agent retires the former device's requests and starts a
fresh discovery retry budget. Learning previously missing identity information
for the same slot, or a serial for a direct keyboard with the same nonzero unit
ID, instead preserves active work and its remaining budget. Replacement cannot
be detected from a slot alone when neither snapshot provides distinguishing
identity, and a direct keyboard without a nonzero unit ID counts as new when its
identity changes.

### MX Creative Console

The MX Creative Keypad and the MX Creative Dialpad are configured on their Keys
tab. Their bindings live in the device's `bindings` like any other key:

- Keypad grid keys are `gridTopLeft` … `gridBottomRight` on page 1 and
  `page2:gridTopLeft` … on later pages (`keypad_pages` is the page count). The
  two keys under the grid turn the page.
- The dialpad's four keys are its `0x1b04` controls. Its dial and roller are
  `DialLeft`/`DialRight` and `RollerUp`/`RollerDown`. A direction runs its
  binding once per step, or scrolls when bound to a scroll action. Binding
  either direction takes that whole control from the device: the other
  direction then does nothing until it is bound too. A control with no bound
  direction stays native. A direction has no press to hold, so a custom
  shortcut on it is always tapped. The device's `thumbwheel_sensitivity` (else the
  app-wide one) sets how many steps a turn makes.
- A single-page keypad keeps its two paging keys native unless it has a live
  key (below) whose value they can adjust.

The keypad's LCD keys have four more per-device settings:

- `key_display_brightness`, `1` through `100` (percent of the range the keypad
  reports, never its bottom value). The agent writes it when the keypad
  connects and when it changes, and only to a keypad that reported HID++
  `0x8040` — the app shows the control only then; absent leaves the panel as
  it is. Of several quick changes, the newest is the level that stays. The
  app's slider shows the level the keypad reads, writes it straight to the
  keypad and saves it once the keypad reads it back; a level the keypad does
  not take is noted beside the slider and not saved. While the keypad is
  asleep or unplugged the app shows no slider and says why.
  `openlogi api key-brightness --save` sets it from the command line.
- `key_faces`, by grid key: how a key is drawn instead of its action's icon.

  ```toml
  [devices."unit:01020304".key_faces.gridTopLeft]
  label = "Build\nall"
  background = "1e3a8a"
  color = "ffffff"
  icon = true
  symbol = { lucide = "hammer" }
  ```

  `label` takes up to two lines, `background`/`color`/`icon_color` are
  `RRGGBB` hex without `#`, `gradient` replaces the background with two colours and a
  `direction` (`vertical`, `horizontal` or `diagonal`), `image` is a picture
  file drawn behind the label, `symbol` is `{ lucide = "<icon name>" }` or an
  `{ emoji = "…" }`, and `icon` keeps the action's icon. A picture file
  replaced at the same path is drawn again within two seconds. A key styled on a
  page that `keypad_pages` later removes loses its style with its binding.
- `per_app_key_faces`, by application and then grid key: the faces a key shows
  while that application is in front, in the same form as `key_faces`. The
  keys are those of `per_app_bindings` and match the application the same way
  (see [Application aliases](#application-aliases)), so a key's label can
  follow its per-app action.

  ```toml
  [devices."unit:01020304".per_app_key_faces."com.anthropic.claudefordesktop".gridBottomRight]
  label = "Best\nPractices"
  symbol = { lucide = "star" }

  [devices."unit:01020304".per_app_key_faces."app:chrome".gridBottomRight]
  label = "Next tab"
  ```

  A profile's `per_app_bindings` and `per_app_key_faces` under one key are one
  profile: the application runs under the most specific key either of them
  holds, and takes both its bindings and its faces from that profile alone.
  A profile's own face wins. A key whose action the profile overrides in
  `per_app_bindings` without a face of its own shows that action's icon, not
  the `key_faces` label, which names a different action. Every other key
  shows its `key_faces` entry. A live key shows one value in every
  application, so it always uses its `key_faces` entry. With an app profile
  open, the Keys tab's Appearance edits that profile's faces; Reset returns
  the key to what the profile inherits. Removing the app profile removes its
  faces with its bindings.
- `live_keys`, by grid key: a key that shows a value instead of running a
  binding.

  ```toml
  [devices."unit:01020304".live_keys.gridMiddle]
  source = "Volume"
  refresh_secs = 5
  on_press = "MuteVolume"
  ```

  `source` is `"Volume"`, `"Clock"`, `{ Battery = "<device key>" }` or
  `{ Command = "<shell command>" }`, whose first output line (or a JSON
  object with `label` and `progress` 0–100) becomes the key's text and bar.
  The key also says what the value is of: a battery source draws a battery
  filled to its charge (red when low, with a bolt while charging) and the
  device's name, and a volume source draws a speaker. The key's own
  `key_faces` entry names any live value: its `symbol` replaces that icon, its
  `label` stands under the value in place of the device's name, and
  `icon = false` hides the icon. A clock shows the time alone.
  A key is read every `refresh_secs` (1–3600) while its page is in view. A key
  on another page is not read and keeps its last value; turning to its page
  reads it at once when `refresh_secs` have passed meanwhile, and shows the
  last value until the read ends. The command runs through the same shell as
  `RunShellCommand`, for at most five seconds; a command still running is not
  started again, at most four commands run at once, and a slow one delays no
  other key. Changing a key's source drops the old source's value and reads
  the new one within a second. What `on_press`, `decrement` or `increment`
  changed is read without waiting for `refresh_secs`: as soon as a shell
  command, AppleScript or workflow has ended, and 0.3 seconds after any other
  action, which does not report its end. A change that shows up later still
  appears with the next regular read. Pressing the key runs
  `on_press`. A key with a `decrement` or `increment` (a volume source has
  both by default) also becomes active for `timeout_secs` (2–300, default 10)
  and is framed: meanwhile the two keys under the grid run `decrement` and
  `increment` instead of turning the page, and a second press ends it without
  running `on_press`. A key with neither, such as a switch, never becomes
  active and runs `on_press` on every press. Volume is read on macOS and Linux only, so the app offers it
  only there; a key set to it elsewhere shows `—`. Linux reads it with
  `wpctl` (WirePlumber) or, where that fails, `pactl` (PulseAudio's tool);
  without either the key shows `—`.

### Application aliases

`[apps.<alias>]` names one application on every platform, so one per-app
profile can follow it from macOS to Linux and Windows. An alias name uses only
ASCII letters, digits, `-`, and `_`. Its fields are:

- `name` (optional): what the GUI calls the application. Without it, the GUI
  uses the name the agent reports for the application, then the alias name.
- `macos`, `linux`, and `windows` (each optional): the identifiers that
  platform reports for the application, as one string or an array. They take
  the same forms as `per_app_bindings` keys. Windows identifiers are
  lower-case, and `exe:<filename>.exe` matches every install path.

```toml
[apps.chrome]
name = "Google Chrome"
macos = "com.google.Chrome"
linux = ["google-chrome", "Google-chrome"]
windows = "exe:chrome.exe"

[devices."<physical-key>".per_app_bindings."app:chrome"]
Back = "PrevTab"
```

A profile keyed `app:<alias>` in `per_app_bindings`, `per_app_key_faces` or
`action_ring.per_app` applies when the application in front has one of the alias's identifiers for
the running platform. On a platform the alias lists no identifier for, the
profile stays in the file and does not apply.

The most specific key wins, in this order:

1. the exact identifier
2. the Windows `exe:<filename>` key
3. the alias that lists the exact identifier
4. the alias that lists `exe:<filename>`

A key in the platform's own namespace therefore wins over an alias profile for
the same application. A profile's `per_app_bindings` and `per_app_key_faces`
share its key, so a key that holds only key faces wins the same way, and the
application then runs the device-wide bindings.

The config stops loading when an `app:` key names an alias that `[apps]` does
not define. It also stops loading when two aliases list the same identifier
for one platform, or when an identifier is empty, starts with `app:`, or is a
Windows identifier with an upper-case letter.

The desktop app shows an alias profile under the alias's name and the icon of
its first identifier on this platform. It does not offer an application in
Recent applications or All applications when that application already runs
under a profile. The desktop app does not create aliases; write them here.

### Flow

`[flow]` holds the cross-machine device handoff settings. Without it, Flow is
disabled. Pairing writes each peer with its pinned public key; write the layout
and devices here. Its fields are:

- `enabled` and `require_modifier` (both default `false`). With
  `require_modifier` on, the cursor crosses a configured screen edge only while
  Control is held.
- `clipboard` (default `true`): text copied here goes with the pointer to the
  computer it crosses to, and text that comes with it from there replaces this
  computer's clipboard. See [Copied text](#copied-text).
- `[[flow.peers]]`: one trusted machine each, with a `name`, its
  `public_key` (`ed25519:` and 64 lower-case hex digits), and optional
  `addresses`. Each address is an IP, a hostname, or `host:port`, tried
  alongside mDNS results; a bare value uses Flow's default port.
- `[[flow.layout]]`: the `edge` of this machine's screen (`left`, `right`,
  `top`, or `bottom`) that leads to `peer`.
- `[[flow.devices]]`: a device Flow may move. `key` is its identity key,
  `serial:` or `unit:`; a route key such as
  `receiver:<receiver-id>:slot:<number>` is rejected. `peer_channels` maps
  `self` and each peer name to the 0-based Easy-Switch slot, `0` to `2`, that
  the device uses for that machine.

```toml
[flow]
enabled = true

[[flow.peers]]
name = "work-laptop"
public_key = "ed25519:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
addresses = ["work-laptop.tailnet.example", "10.0.0.7"]

[[flow.layout]]
edge = "right"
peer = "work-laptop"

[[flow.devices]]
key = "unit:0f1e2d3c"
peer_channels = { self = 0, "work-laptop" = 1 }
```

The Flow window shows "Can't switch yet" when moving the pointer off an edge
cannot switch from this computer. Other computers can still switch to it. The
window names the reason:

- This session does not let OpenLogi read the pointer, as on Wayland. Switch
  back with the device's Easy-Switch button.
- `app_settings.capture_mouse_events` is `false`. Set it to `true`; it takes
  effect when the background agent restarts.
- The OS mouse hook is not running. On macOS and Linux, check Permissions in
  Settings. On Windows, quit OpenLogi from its icon in the taskbar notification
  area and open it again.

The config stops loading when a peer name is empty, `self`, or has surrounding
whitespace or control characters, two peers share a name or public key, two
layout entries use the same edge, a layout entry or `peer_channels` names a
peer that `[[flow.peers]]` does not define, two device entries share a key, a
device has no `self` slot, or two machines share one slot.

Update OpenLogi on every computer that shares devices through Flow. A computer
on 0.9.0 still connects, but it refuses a handoff while its own device list
wrongly shows the device as connected, so updating only the other one does not
help. Older versions also omit the state revisions used to recover from a
handoff result overtaken by newer device reports. A mixed-version pair can
still count a device that came straight back as away until the device or the
computers reconnect.

A keyboard that is asleep when you move the pointer to another computer cannot
be switched. It wakes on the computer it was on, and Flow then sends it on while
the mouse is still at the other computer. The first keys you type still go to
the computer it wakes on.

- A keyboard that you switch over yourself with its Easy-Switch button stays
  where you put it. So does one that wakes after the two computers lost their
  connection.
- A second mouse or a trackball does not follow. Move its pointer off the edge.
- After the background agent restarts, or after you turn Flow off and on, change
  `clipboard` or a computer in `[[flow.peers]]`, or add the keyboard to
  `[[flow.devices]]`, a sleeping keyboard has to connect to that computer once
  before it can follow.

Over Bluetooth a mouse can take several seconds to connect to the other
computer. The pointer then moves to the edge you entered through when the mouse
connects, up to 15 seconds after the switch.

After a Flow handoff to Windows, the first wheel notch can scroll in the opposite
direction if you scroll before the mouse accepts its saved scroll direction.
See [Windows wheel direction after handoff](FLOW-PROTOCOL.md#windows-wheel-direction-after-handoff).

#### Copied text

Text you copied goes with the pointer when both computers run Windows and have
`clipboard` on. macOS and Linux do not send or receive it yet. Only plain text
goes, up to 1 MiB of UTF-8; formatting, images, and files stay.

It goes over the same encrypted connection as the handoff, and only to the
computer the pointer crosses to. What a password manager marks as private never
goes. A password you select and copy yourself carries no such mark, so it does.

Text you copy here while text from the other computer is on its way stays. On
Windows, text that came through Flow can be sent back on the next crossing.

Changing `clipboard` reconnects the computers.

## Actions

Action names are the serialized Rust variant names, including `Copy`,
`BrowserBack`, `PlayPause`, `MuteMicrophone`, `CycleDpiPresets`, and `ShowActionsRing`.

Bind `MuteMicrophone` to a button, keyboard key, or Actions Ring slot to toggle
the default input device’s mute on macOS and Windows. Linux sends the native
microphone mute key, which the desktop environment handles. The optional mute
indicator is available on macOS only; see `[app_settings]` above.

`MouseButton6` to `MouseButton9` press an extra mouse button, for apps that bind
one, such as CAD programs, Blender, and games. The desktop app lists them as
**Button 6** to **Button 9**. An app may count them differently:

| Action | macOS button number, from 0 | Linux evdev code | X11 button |
| --- | --- | --- | --- |
| `MouseButton6` | 5 | `BTN_FORWARD` | 10 |
| `MouseButton7` | 6 | `BTN_BACK` | 11 |
| `MouseButton8` | 7 | `BTN_TASK` | 12 |
| `MouseButton9` | 8 | `0x118` | 13 |

Windows cannot synthesize a button past 5. The desktop app leaves these actions
out there, and one written into the file by hand does nothing when pressed.

On Linux, `PlayPause`, `NextTrack`, and `PrevTrack` go over D-Bus MPRIS to
the player in use: the first one playing, else the only paused one, else the
only player on the bus. When several players are paused or stopped, the bus
cannot tell which one was used last, so OpenLogi presses the media key instead
and the desktop's media-key daemon picks the player. A player that does not
report its status within 250 ms counts as unknown, and the D-Bus calls run on
their own thread, so a hung player never delays other buttons.

`TogglePrecisionMode` switches a mouse between its saved speed and its
slowest speed, as in Logi Options+:

| Mouse | Slowest speed | Saved speed | When none is saved |
| --- | --- | --- | --- |
| Has `0x2205` and no adjustable DPI, such as the MX Ergo | 0.125× | `pointer_speed` | 1× |
| Has adjustable DPI (`0x2201` / `0x2202`) | The lowest DPI the sensor lists | `dpi` | The sensor's default DPI |

`CycleDpiPresets` also switches precision mode on a `0x2205` mouse, because
that mouse has no adjustable DPI; DPI presets saved for it are ignored. This
makes the MX Ergo's precision button work with its default binding. On a mouse
with adjustable DPI, `CycleDpiPresets` keeps cycling the DPI presets.

A mouse with a DPI LED (HID++ `0x1300`), such as the MX Ergo, shows the mode
on that LED, as in Logi Options+. The LED lights when precision mode starts
and goes dark when it ends. OpenLogi takes control of the LED from the
firmware the first time precision mode starts, and keeps it. A mouse that
never uses precision mode keeps the LED behavior of its firmware.

Precision mode stays on when the mouse reconnects. It ends at the next press,
at a speed or DPI change from the desktop app or `config.toml`, and at a
binding change for that mouse. On a mouse with adjustable DPI, a DPI preset
action also ends it. A change made while the mouse is offline also ends it,
and the mouse reconnects at its saved speed, or at the speed for none saved.
After an agent restart, precision mode is off. A mouse with a saved speed gets
that speed when the agent connects to it. A mouse without one keeps the
slowest speed until precision mode is switched on and off again.

`DpiShift` uses the lowest configured DPI preset while held and restores the previous DPI on release. Starting a shift ends precision mode. If no DPI was saved or selected before precision mode began, release restores the sensor's default DPI, including after a quick tap. A failed release restore remains pending and runs again when the mouse reconnects, even with no saved DPI. If the sensor reports no default, OpenLogi leaves the DPI unchanged and logs a warning; save a DPI to give it an explicit restore target.

`EasySwitchChannel1`, `EasySwitchChannel2` and `EasySwitchChannel3` (shown as
**Easy-Switch Channel 1** to **3** in the action list) move a device to one of
its Easy-Switch channels, as its own channel key does (HID++ `0x1814`). Bind
one to a mouse button, a keyboard control or an Actions Ring slot; the device
that fires it is the one that moves.

- The device disconnects from this computer once the request is out, and
  returns when its own channel key is pressed. A channel with no paired
  computer is refused before anything is sent, but only on a device that
  reports its channels (HID++ `0x1815`). A device with `0x1814` alone, such
  as the MX Master 3, cannot be checked: the request is sent to whatever the
  channel holds.
- A keyboard with `host_switch_targets`, or a device listed there, moves with
  the rest of its link, as when the keyboard's own host key is pressed. The
  channel number is then the keyboard's: Channel 2 on the mouse moves the
  keyboard to its channel 2, and the mouse to the slot for the same computer.
- A function key (F1–F12) binds across every keyboard, so the agent cannot tell
  which keyboard pressed it. The editor does not offer these actions there, and
  the agent passes such a key through if a hand edit binds one.
- A button that the OS input hook delivers, rather than HID++ diversion, names
  no device. Its bindings belong to the selected device, so the action moves
  the selected one.
- If the device's receiver slot is paired to another device before the request
  runs, the request is refused.

Payload actions use a one-key inline table:

```toml
Back = { CustomShortcut = "Cmd+Shift+P" }
Forward = { HoldShortcut = "Ctrl+Space" }
GestureButton = { TapKeyHoldingModifiers = "Cmd+Tab" }
MiddleClick = { OpenApplication = { path = "~/Downloads", display_name = "Downloads" } }
DpiToggle = { short = "ShowDesktop", long = "MissionControl" }
```

### Type Text

`TypeText` types a literal string into the focused application. Bind it to a button, keyboard key, Actions Ring slot, or workflow step, for example `Back = { TypeText = "Hello, world!\n" }`. Newline and tab press Enter and Tab, so the application may submit a form or move focus. Type Text never reads or replaces the clipboard.

| Session | Text transport and limits |
| --- | --- |
| macOS | Unicode keyboard events, with the existing Accessibility permission. |
| Windows | `SendInput` Unicode packets, including Chinese and emoji as UTF-16 surrogate pairs. Applications must accept Unicode input. Windows blocks injection into a higher-integrity application, such as an administrator window, and into the secure desktop. |
| Linux X11 | XTEST uses existing layout keys where possible and temporarily maps unused keys for other characters, including Chinese and emoji. Long texts are split into batches when their distinct characters exceed the available spare keys. Requires XTEST and an unpressed, unmapped spare key for characters outside the layout; OpenLogi restores the mapping, held modifiers, layout group, and Caps Lock state. A latched one-shot modifier or group is refused rather than consumed. |
| Linux Wayland with `zwp_virtual_keyboard_manager_v1` | A private Unicode keymap, as in `wtype`. Compositors such as Sway, Hyprland, and labwc expose this protocol; the compositor must also authorize the client. Chinese and emoji do not need keys in the physical layout. |
| Linux Wayland without that protocol, including GNOME/Mutter and KDE/KWin | Layout-mapped uinput keystrokes. Shift, AltGr, and dead-key/compose sequences follow the compositor's keymap and the agent's locale. Requires write access to `/dev/uinput`, normally granted by OpenLogi's udev rules. Any character that cannot be mapped rejects the entire string before typing begins. |

On the mapped-uinput path, KDE's keyboard service reports the active layout group. When the active group is unknown, OpenLogi types only if every group gives the complete string identical keystrokes. OpenLogi temporarily lifts and restores modifiers held by its own actions without ending their holds. **Release physical modifiers before using this fallback:** Wayland does not let OpenLogi neutralize a modifier held on another keyboard. Caps Lock follows the keyboard LEDs exposed by Linux; unavailable LEDs mean Caps Lock is assumed off, and disagreeing LEDs reject the string. A compositor-provided keymap and a matching locale compose table are required.

GNOME/Mutter and KDE/KWin therefore cannot currently type layout-independent Chinese or emoji through OpenLogi's Wayland fallback. Supporting those characters without the clipboard needs an authorized text/input-method integration or compositor support for a text-capable emulation protocol, such as libei's `ei_text`. A RemoteDesktop portal session with ordinary libei keycodes alone still uses the compositor's layout and does not solve arbitrary Unicode. OpenLogi does not open such a portal session or register an input method.

On Linux and Windows, a dedicated worker serializes complete text actions, so long text does not occupy the input callback and two text actions do not interleave. Workflow steps wait for their text before continuing. Other applications and physical typing can still change focus or input state during an action. A transport failure is logged and stops the action; OpenLogi does not retry a partially typed string through another transport. Windows also attempts to release unfinished Unicode packets and restore lifted keys after a partial `SendInput`; Windows can deny those recovery events too.

X11 changes all spare-key mappings for a batch in one request, waits for clients to fetch the keymap, and keeps that mapping stable until the batch finishes and settles. The original map is restored once at the end. A client slower than the settling interval can still read a later mapping and type a wrong character, particularly between batches. X11 provides no acknowledgement that an application consumed a keymap change. Wayland applications must also handle Unicode keymaps correctly: native GTK accepted Chinese and emoji in testing, while the tested Chromium build truncated a non-BMP emoji even though its key event named the correct character.

### Workflows

Select **Workflow…** from a keyboard key's Power User list, a mouse button's action picker, or an Actions Ring slot. Existing workflow bindings show **Edit workflow…** in the mouse and ring pickers. All three use the same step editor.

Use **Add Step** to insert typed text, a key or shortcut, a delay in milliseconds, or a shell command. AppleScript steps can be added only on macOS. Existing AppleScript steps remain visible and editable on other platforms, with a warning that they run only on macOS. [Type Text](#type-text) has the same platform and session limits inside workflows as it does in a standalone binding.

Edit a step's field directly. Text and script fields accept multiple lines. The arrow buttons move a step one position; the remove button deletes only that step. **Save Workflow** commits the complete ordered list. **Cancel** discards the draft. An empty list, empty text, an invalid shortcut, a blank command, or a delay outside the unsigned 64-bit whole-millisecond range disables saving and shows an inline explanation. Zero milliseconds is valid.

### Custom shortcuts

In the desktop app, `CustomShortcut` can also be bound directly without editing
`config.toml`: select a key in a keyboard's **Keys** tab and choose **Power
User → Custom Shortcut** in the inspector, or select an **Actions Ring** slot
and choose **Custom Shortcut**. Both editors accept the `Modifier+Key` (or
single-key) chord syntax below — such as `Cmd+Shift+P`, `Ctrl+Alt+T`,
`Super+End`, or `PageUp`. The keyboard editor shows an inline error on Save
for bare modifiers (such as `Ctrl+Shift`) or unrecognised key names and keeps
the draft open. The Actions Ring editor uses **Add** and shows an inline error while keeping invalid input available to correct.

On Linux, `OpenApplication` decides how to run `path` in this order:

- A URL (`scheme://…`) goes to `xdg-open`.
- A `.desktop` file is activated with the first launcher installed: `gio
  launch`, then `kioclient exec`, then `kioclient5 exec`. With none
  installed it goes to `xdg-open`.
- A path containing `/` runs directly when it is an executable file;
  anything else, such as a folder or a document, goes to `xdg-open`.
- A bare name runs the program of that name on `PATH`. When there is none,
  it is matched, ignoring case, against the desktop entries in
  `$XDG_DATA_HOME/applications` and each `$XDG_DATA_DIRS/applications`, by
  file name (`dolphin` for `org.kde.dolphin.desktop`) or untranslated
  `Name=`; the first match is activated as above. With no match it goes to
  `xdg-open`.

Chord modifiers are `Cmd`, `Ctrl`, `Alt`, `Shift`, and `Super`. `Cmd` is the
cross-platform primary modifier: Command on macOS, Control on Linux and Windows,
so `Cmd+C` copies everywhere. `Super` (aliases `Win`, `Meta`) always presses the
platform's logo key — Command on macOS, the Windows key, `KEY_LEFTMETA` on Linux —
so `Win+L` locks Windows and `Super+End` reaches GNOME and KDE shortcuts bound to
Super.

A chord names the character, not the key's position: `Ctrl+Z` presses the key
that types `z` under the active keyboard layout. On Linux a chord also gets the
modifier the layout needs for a symbol, such as Shift for `/` on QWERTZ and
AZERTY or `AltGr` for `[`. A digit presses its key in the digit row without a
modifier, also where the layout types it only with one. A character the layout
does not type keeps the key's US position.

On Linux the layout comes from the Wayland compositor or the X server. With
several layouts in a Wayland session, only KDE Plasma tells OpenLogi which one
is active; other desktops use the first. While the desktop does not answer, the
last layout it reported counts. A chord that needs a layout before the first
answer is not sent.

A chord has exactly one other key, and it may stand alone (`PageUp` with no
modifier): a letter, a digit, `` - = [ ] \ ; ' ` , . / ``, `F1` to `F20`,
`Enter`, `Escape` (`Esc`), `Backspace`, `Tab`, `Space`, the arrows `Left`,
`Right`, `Up`, `Down`, the editing keys `Insert` (`Ins`), `Delete` (`Del`),
`Home`, `End`, `PageUp` (`PgUp`), and `PageDown` (`PgDn`), or `PrintScreen`
(`Print`, `PrtSc`, `PrtScn`, `PrtScr`). Names are case-insensitive. On macOS,
`Insert` presses the Help key and `PrintScreen` presses F13, the key macOS
reads a PC keyboard's Print Screen as.

`PrintScreen` presses the key itself, so a screenshot tool that listens for
Print Screen, such as ShareX or Greenshot, receives it. On Windows and macOS,
the `Screenshot` and `CaptureRegion` actions press the system's own screenshot
shortcuts instead.

Keypad keys have their own names, since `+` separates chord tokens and a keypad
digit is a different key from the top-row one: `Numpad0`–`Numpad9`,
`NumpadPlus`, `NumpadMinus`, `NumpadMultiply`, `NumpadDivide`, `NumpadDecimal`,
`NumpadEnter`, and `NumpadEquals` (the `=` key on Mac keypads), as in
`Ctrl+Alt+Shift+NumpadMinus`. `NumpadEnter` stays distinct from `Enter`.
Num Lock and Clear are not shortcut keys: HID usage `0x53` means Num Lock on
PC keyboards and Clear on Mac keyboards, and the separate Keypad Clear usage
`0xD8` has no portable mapping. OpenLogi does not toggle Num Lock to send a
keypad shortcut. As on a physical keypad, Linux and Windows may read a keypad
digit as its navigation key while Num Lock is off. On Windows, `NumpadEquals`
uses the OEM keypad-equals virtual key; support depends on the keyboard layout
and receiving application.

`CustomShortcut` emits an immediate key-down/key-up pair. `HoldShortcut` keeps
the chord down until the originating physical button is released, and also
releases it if capture is interrupted, the binding becomes invalid, or the
agent shuts down. Use it for push-to-talk and other hold-to-activate controls.

`TapKeyHoldingModifiers` splits the chord: the modifiers are held for the same
lifetime as `HoldShortcut`, while the ordinary key is tapped exactly once when
the press starts. That is what an application switcher needs. `Cmd+Tab` steps
one window forward and leaves the switcher on screen until the button is
released, where `HoldShortcut` would hold Tab down too and let key repeat walk
the switcher to its last window, and `CustomShortcut` would release Cmd at once
and dismiss it. The same shape covers ``Cmd+` ``, `Alt+Tab`, and an IDE's
`Ctrl+Tab`. A chord with no modifier degrades to a plain tap of its key. If
another button is already holding the same key through `HoldShortcut`, the tap
is skipped and only the modifiers go down, so that button keeps its key held.

`HoldModifier` holds one or more bare modifiers with no ordinary key, under
those same lifetime and release rules. The shortcut actions all require a key
and reject a bare modifier string, so this is the shape that binds a button to
Ctrl, Shift, Alt, Cmd, or Super alone. The held modifier composes with input
from other devices: hold it on the mouse, type on the keyboard, and the
keystroke arrives modified. Combine modifiers with `+`, as in `HoldModifier =
"Ctrl+Shift"`, using the chord modifier names above.

On macOS the held modifier composes through the virtual HID keyboard that
release builds type synthesized keys on: a modifier it holds is part of the
hardware modifier state, exactly like one held on a real keyboard. Builds
without that keyboard, such as local and development builds, post keys as
`CGEvent`s instead. There the modifier is still held, so menus switch to their
alternate items, but keys typed on another keyboard do not pick it up, as with
every other synthesized key.

A `{ short = ..., long = ... }` binding waits for the button's outcome instead
of firing on press. Releasing before 500 ms fires `short`; keeping the button
down for 500 ms fires `long` exactly once, and the later release does not also
fire `short`. If capture is interrupted, the binding changes, or the agent
shuts down before either outcome, neither action fires. A source that can only
report an instantaneous button pulse falls back to `short`. `long` may itself
be a `HoldShortcut`, in which case its chord stays down from the 500 ms
threshold until the physical release.

Long-press pairs currently apply to global device `bindings` and are authored
in TOML. The GUI presents their `short` action; changing that button in the GUI
replaces the whole pair with the selected single action. `per_app_bindings` and
`keyboard.bindings` remain single-action maps.

A gesture-direction map on `MiddleClick`, `Back`, or `Forward` keeps the cursor
still while the button is held, when the mouse can report raw movement for that
button: OpenLogi then reads the movement from the mouse over HID++ instead of
following the cursor. On Linux and Windows, a button without raw movement falls
back to the mouse hook. Its gestures still work, but the cursor moves with them.
`openlogi diag controls` lists `divertable, raw-xy` for a button that supports
this.

A wheel-hold binding on `Back` or `Forward` turns the main scroll wheel into a
virtual thumb wheel while the button is held, as Logi Options+ offers on mice
without a thumb wheel such as the MX Anywhere family:

```toml
Back = { click = "BrowserBack", wheel = "HorizontalScroll" }
```

Turning the wheel away from you scrolls left and toward you scrolls right,
reversed when the device's `invert_scroll` is on. Releasing the button without
turning the wheel fires `click`; a press that scrolled fires nothing else. It is
off unless you bind it.

The held scroll needs raw-wheel reporting on that button, which only some
firmware offers, and the mouse hook, so OpenLogi can post the scroll (on macOS,
the Accessibility permission). Without either, OpenLogi captures the button for
`click` alone, as it does a long-press pair, and the wheel scrolls as usual.
With mouse capture turned off the button keeps its native function, like every
other mouse binding. While the button is diverted the wheel scrolls only through
OpenLogi, so OpenLogi hands both back to the firmware when the binding changes,
the device disconnects, or the agent exits. It never sets the firmware's
persistent flag, so the diversion does not outlive a device power cycle.

In the desktop app, select `Back` or `Forward` in the default profile and pick
**Hold to scroll sideways** in the **Mode** list. The list shows one row per
way the button can behave: **Single action**, **Gestures**, **Hold to scroll
sideways** and **Hold and drag**, each only on mice that can run it. A mode
carried over to another mouse stays listed while the button is in it, so it can
be left. Picking a mode keeps the button's click action: leaving gesture mode
keeps the gesture map's `Click` as the press, and picking **Gestures** again
restores the saved directions. Picking a different action for the button keeps
the wheel hold and changes `click`. The setting is per device, not per
application, so the list shows only in the default profile: an app profile that
gives the button its own action replaces the wheel hold in that application.

A drag-hold binding on `Back` or `Forward` plays a trackpad swipe while the
button is held and the mouse moves, as Mac Mouse Fix's click and drag does:

```toml
Back = { click = "Paste", drag = "ThreeFingerSwipe" }
Forward = { click = "Copy", drag = "TwoFingerSwipe" }
```

`TwoFingerSwipe` scrolls the view under the pointer with the hand, glides
on after a flick, and swipes between pages where the app supports it.
`ThreeFingerSwipe` switches Spaces sideways, opens Mission Control upward and
App Exposé downward, following the hand; on release the Dock finishes or
springs back as it does on a trackpad. Releasing the button before the mouse
has moved about 0.3 mm fires `click`; a press that dragged fires nothing else.
OpenLogi works that distance out from the DPI it last set, including the one
precision mode or a held DPI shift sets, or from 1000 DPI when it has set none
since the mouse connected. While a drag-hold button is held, the thumb wheel
beside it is ignored, so a thumb brushing it does not scroll sideways mid-swipe.

The swipe needs macOS, raw-XY reporting on that button (the device reports
it as the `drag_hold` capability), and the mouse hook, so OpenLogi can post
events (the Accessibility permission). Without them OpenLogi captures the
button for `click` alone. The pointer stays still while you drag, as on a
trackpad: OpenLogi cannot tell when a page stops scrolling, so a pointer
following the hand would run off the page at its end. Canceling the press, by a capture change or
a binding reload, ends the swipe without a glide, and a session that ends
stops a glide still running.

In the desktop app, select `Back` or `Forward` in the default profile, pick
**Hold and drag** in the **Mode** list, and choose what the drag plays:
**Scroll and swipe pages** (`TwoFingerSwipe`) or **Spaces and Mission Control**
(`ThreeFingerSwipe`). The mode appears only on macOS, on mice that report raw
XY on that button. A binding carried over still shows it without the swipe
choice, so it can be left.
Picking a different action keeps the drag and changes `click`. Like wheel hold
it is per device: an app profile that gives the button its own action replaces
it there.

An Actions Ring entry wraps the action and may add an icon or literal label:

```toml
Top = { action = { CustomShortcut = "Cmd+Shift+P" }, icon = "Keyboard", label = "Command Palette" }
```

`ShowActionsRing` is rejected inside a ring slot to prevent recursive rings.

The ring chooses a slot by direction. A slot lights up as soon as the pointer
leaves the centre circle. Inside the circle nothing is chosen: a click there,
or a held trigger released there, closes the ring. While the ring is open, aim
at a slot and click the primary button to run that action, or click the centre
cancel mark to close it without an action. A right click anywhere on the ring
also closes it without running the slot it is aimed at.

On Linux Wayland sessions, the agent starts the Actions Ring overlay helper
natively by default. Setting `OPENLOGI_OVERLAY_X11=1` in the agent's
environment while `DISPLAY` is nonempty clears `WAYLAND_DISPLAY` and
`WAYLAND_SOCKET` for the overlay helper alone so it runs on XWayland, keeping
the agent on Wayland for focused-application tracking and per-application
profile switching. Unset or any other value leaves native display selection
unchanged. See
[Optional XWayland fallback for the Actions Ring](INSTALL-linux.md#optional-xwayland-fallback-for-the-actions-ring)
for systemd setup and caveats.
