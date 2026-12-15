# Timed keyboard macros

A macro is a short script of key presses with exact timing: when each key
goes down, how long it stays down, when it comes up, and how long to wait
before the next step. Bind one to any mouse button, a gesture direction, the
main wheel's up or down, or the thumb wheel's two directions, in the default
profile or in a per-app profile.

A macro is stored as the text you write. The editor, the recorder and
`config.toml` all use that one format.

## Example

```text
# Open slot 4, then step right four times
tap 4
wait 100
tap Right x4 delay=50
```

This taps `4` (held 40 ms, the default), waits 100 ms, then taps the right
arrow four times with 50 ms between the taps. Games that ignore very short
key presses usually need a longer hold; raise it for the whole macro with
`defaults hold=60`, or for one step with `hold=60`.

## Syntax

One step per line. Blank lines are ignored. `#` starts a comment; a comment
on the first line is the macro's title, shown on the button's card.

| Line | What it does |
| --- | --- |
| `tap <key> [hold=<t>] [delay=<t>] [x<N>]` | Press the key, hold it, release it. `x<N>` repeats the tap N times (1–100). |
| `down <key> [delay=<t>]` | Press the key and leave it down. |
| `up <key> [delay=<t>]` | Release a key that an earlier `down` pressed. |
| `wait <t>` | Do nothing for this long. |
| `defaults [hold=<t>] [delay=<t>]` | Change the default hold and delay for the steps below it. |

Commands and option names are case-insensitive.

### Keys

Keys use the same names as custom shortcuts: `A`, `4`, `F5`, `Left`, `Right`,
`Up`, `Down`, `Enter`, `Space`, `Tab`, `Escape`, and so on. A key can carry
modifiers, as in `tap Ctrl+Shift+P`, which presses and releases the whole
chord together. A modifier on its own is a key too: `down Shift`, `up Shift`.

A letter, digit or symbol names the key that types it under the keyboard
layout in use when the macro plays, not a position on the keyboard. There is
one of each modifier, played as the left one.

### Durations

A bare number is milliseconds. `100`, `100ms` and `1.5s` are all accepted.
One hold, delay or wait can be 60 seconds at most.

### Timing rules

- **hold** is how long a `tap` keeps the key down. Default 40 ms.
- **delay** is the pause after a step before the next one starts. Default
  50 ms.
- The default delay is left out before a `wait` line and after the last step,
  so `tap 4` / `wait 100` / `tap Right` puts exactly 100 ms between the
  release of `4` and the press of `Right`. A `delay=` written on a step always
  applies.
- With `x<N>`, the delay also separates the repeats.
- Steps are scheduled against the start of the macro, not against each other,
  so small scheduling errors do not accumulate over a long macro.

### Holding a key across steps

```text
down Shift
tap Left x3
up Shift delay=100
tap Ctrl+C
```

`down` and `up` let a key stay pressed while other steps run. A key still
down when the macro ends is released automatically.

### Errors

The editor checks the text as you type, underlines the problem and reports it
with its line and column, for example ``Line 3, column 5: unknown key `Rihgt` ``.
**Add** stays disabled until the text is a valid macro. These are errors:

- an unknown command, key or option, or a malformed duration or repeat count
- `up` for a key that is not down, `down` for a key that already is, or `tap`
  of a key that is being held, also with other modifiers: `tap Ctrl+A` after
  `down A` (`tap Ctrl+A` after `down Ctrl` is fine)
- a macro with no steps, more than 2000 key events, or longer than 10 minutes

## Recording

In the macro editor, click **Record**, press the keys, then click **Stop**.
The recorder writes what you pressed as macro text, with the hold and delay
you actually performed on every line:

```text
tap 4 hold=62 delay=118
tap Right hold=48 delay=71
tap Right hold=51
```

A key pressed and released on its own becomes a `tap`. Keys that overlap
become `down` and `up` lines. Edit the result like any other macro: round the
numbers, collapse repeats into `x<N>`, add a title.

Each line appears in the editor as you press its key, and the editor
scrolls to keep the newest line in view. While a key is still
held it shows as a `down` line, and becomes a `tap` when you release it with
nothing pressed in between.

Things to know:

- Recording replaces the editor's text from the first key you press. A
  recording with no keys leaves it alone.
- Recording stops if you click anywhere outside the Record button.
- Keyboard auto-repeat is ignored; a held key is one press.
- A key still down when you stop is held until that moment.
- A pause or hold longer than 60 seconds is written with extra `wait` lines. A
  recording longer than 10 minutes has to be shortened before it can be added.
- Shift with a digit or symbol key cannot be recorded, because the key
  arrives as the character it types (`}` rather than `]`). The editor says how
  many keys it skipped. Type those steps by hand: `down Shift`, `tap ]`,
  `up Shift`.
- Keys the operating system keeps for itself (the Windows key's Start menu,
  Alt+Tab, Ctrl+Alt+Del) may not reach the recorder.

## The macro library

**Macros** in the main window's header opens the macro library: macros saved
under a name, to bind in as many places as you like.

- **New macro** starts an empty one. Give it a name, type or record its
  steps, and **Save**. Save stays disabled until the name is filled in and
  the text is a valid macro.
- Selecting a saved macro loads it for editing. **Save** updates it, and
  every binding that uses it plays the new steps from then on. Selecting
  another macro, or closing the window, with changes unsaved asks before
  discarding them.
- Changing the name and saving renames the macro in every binding that uses
  it.
- **Used by** lists each device, application profile and control the macro
  is bound to.
- **Delete** asks once more, then removes the macro and resets what used it:
  a button, key or per-application override goes back to its default, an
  Actions Ring slot is emptied, and one direction of a gesture or one half
  of a long-press binding becomes Do Nothing.

Names are at most 60 characters and unique. They are matched exactly,
including case.

### Importing Smart Actions from Logi Options+

**Import from Options+…** in the macro library reads the Smart Actions of the
Logi Options+ installed for your user account and lists them. Tick the ones
you want and choose **Import**. Each becomes a saved macro under its Options+
name; if that name is already in the library, the import is saved as
`Name (2)` and the existing macro is left alone.

- Only keyboard steps are imported: recorded key sequences, single
  shortcuts and delays. Text, application, mouse and other steps are left
  out, and the list says which kinds were left out of each Smart Action. A
  Smart Action with no keyboard step cannot be imported.
- Options+ stores the pause before each key and no hold time. The pauses are
  kept as each line's `delay=`, and a delay step ahead of the first key as a
  `wait`; the time before the first key of a recording is dropped. Every tap
  gets the default 40 ms hold. Adjust the text after importing if a game needs
  longer holds.
- Letters, digits and symbols are imported by their name on a US keyboard.
  Options+ stores key positions, so under another layout check them after
  importing. A Smart Action that presses Right Alt (AltGr) cannot be imported,
  except on a Mac, where it is the same as Left Alt.
- Button assignments are not imported. Bind the imported macros from each
  control's action picker.
- Options+ is not changed. OpenLogi reads a private copy of its
  `macros.db`, so the import works whether or not Options+ is running.
- The Options+ file format is undocumented and may change. A Smart Action
  this version cannot read is skipped or listed with the reason.

Options+ runs on Windows and macOS; the button is not shown on Linux. The
macOS location is taken from where Options+ documents its data and has not
been tried.

## Binding a macro

In the Buttons tab, select a control and open its action picker.

- To use a macro from the library, pick it under **Saved macros** at the top
  of the action list. Keyboard keys and Actions Ring slots list saved macros
  the same way.
- To write one just for this control, use the **Macro** section: it holds
  the editor, and **Add** binds the macro. Reopening the picker on a button
  that already runs such a macro loads it for editing. **Macro library…**
  opens the library.

- **Buttons**, including Back, Forward, the mode-shift button, the gesture
  button and the MX Master 4 haptic panel, bind like any other action. A
  macro runs when the button is pressed; releasing the button does nothing.
- **Gesture directions** take a macro the same way.
- **Thumb wheel**: open the wheel's picker, and under **Custom** choose
  **Thumb Wheel Up** or **Thumb Wheel Down**.
- **Main wheel**: select the middle button, then choose **Wheel Up** or
  **Wheel Down** above its action card. **Use normal scrolling** gives that
  direction back to the system.

In `config.toml`:

```toml
[devices."receiver:aabbccdd:slot:1".bindings]
Back = { Macro = "tap 4\nwait 100\ntap Right x4 delay=50" }
WheelScrollUp = { Macro = "tap PageUp" }

[devices."receiver:aabbccdd:slot:1".per_app_bindings."exe:game.exe"]
Forward = { Macro = "tap 4 hold=60" }
```

A saved macro lives in the top-level `[macros]` table and is bound by name:

```toml
[macros]
"Step right" = """
tap 4
wait 100ms
tap Right x4 delay=50
"""

[devices."receiver:aabbccdd:slot:1".bindings]
Forward = { SavedMacro = "Step right" }
```

A binding that names a macro the table does not hold loads, and plays
nothing.

## Playback and retriggering

A macro plays on its own thread. It never blocks the mouse, other bindings
or the settings window.

**One macro plays at a time.** If a macro is triggered while any macro is
still playing, the new trigger is dropped. It is not queued, and it does not
restart or cancel the one in progress. Press the button again after the macro
finishes to run it again.

On a wheel this means one notch starts the macro, and further notches while
it plays do nothing. Notches cannot pile up into overlapping or back-to-back
runs. A wheel bound to a macro (or any action) no longer scrolls in that
direction.

Wheel details:

- The main wheel fires once per notch. On a high-resolution wheel, partial
  movements add up to a notch, and a partial movement left idle for 300 ms is
  forgotten. One wheel event starts at most four actions.
- The thumb wheel fires once per turn past its sensitivity threshold, with a
  200 ms cooldown, exactly as for its other actions.

## Limits and known gaps

- A macro sends keyboard keys only: no mouse clicks, text typing or commands.
  Use a Workflow for those.
- A macro cannot be stopped once started, other than by quitting OpenLogi. If
  OpenLogi is killed mid-macro, a key it was holding can stay logically down
  until you press and release that key.
- With **Smooth wheel** on, the mouse reports its wheel to OpenLogi directly:
  its notches are counted exactly, and its own bindings apply. The next two
  points are about a main wheel without it.
- The main wheel uses the selected device's bindings whichever mouse turned
  it, as buttons seen by the system's mouse hook do: any mouse on Windows,
  where the hook cannot tell them apart, and any Logitech mouse on macOS and
  Linux.
- macOS reports how many lines the wheel scrolled, after its own
  acceleration, and not how many notches it turned. A fast turn there can fire
  more than once per notch. Turn **Smooth wheel** on to avoid it, where the
  mouse offers it.
- **Wheel Up** and **Wheel Down** are the directions the wheel scrolls, with or
  without Smooth wheel, so reversing the scroll direction swaps them.
- On macOS, a turn made with Accessibility Zoom's modifiers held zooms the
  screen, whatever the direction is bound to.
- On macOS, `tap Ctrl+Left` and `tap Ctrl+Right` may not switch Spaces. Bind
  **Previous Desktop** or **Next Desktop** for that.
- Error messages from the macro parser are in English in every language.
