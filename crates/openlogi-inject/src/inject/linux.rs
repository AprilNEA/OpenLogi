//! Linux helpers for synthesising OS-level input events via a shared `uinput`
//! virtual device.
//!
//! The device is created lazily on first use. If `/dev/uinput` is inaccessible
//! (missing group membership or udev rule) every call logs a `warn` and returns
//! without panicking.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{
    LazyLock, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode};
use zbus::blocking::Connection as DbusConn;

use openlogi_core::binding::{
    Action, Effect, KeyCombo, MediaKey, MouseButton, NativeAction, Shortcut,
};
use openlogi_core::scroll::ScrollDelta;

use super::{HeldKey, HeldOutput, KeyPhase, QuantizedScroll, ScrollQuantizer};

const HIGH_RES_UNITS_PER_TICK: f64 = 120.0;

#[derive(Default)]
struct ScrollOutput {
    high_resolution: ScrollQuantizer,
    legacy: ScrollQuantizer,
}

static SCROLL_OUTPUT: LazyLock<Mutex<ScrollOutput>> =
    LazyLock::new(|| Mutex::new(ScrollOutput::default()));

/// Linux implementation: classify `action` into an [`Effect`] and inject the
/// resulting events via a shared `uinput` virtual device.
pub(super) fn execute(action: &Action) {
    match action.effect() {
        Effect::None => {}
        // Extra mouse buttons: BTN_SIDE/BTN_EXTRA are the evdev side
        // buttons ("back"/"forward") browsers handle natively.
        Effect::Click(button) => click(mouse_button_code(button)),
        Effect::Shortcut(shortcut) => press_combo(&combo(shortcut)),
        Effect::Key(combo) | Effect::HeldKey(combo) => press_combo(combo),
        Effect::Scroll { dx, dy } => dispatch_scroll(dx, dy),
        Effect::Media(key) => dispatch_media(key),
        Effect::Native(native) => dispatch_native(action, native),
        Effect::Script(script) => super::dispatch_script(script),
        Effect::Text(text) => type_text(text),
        Effect::AgentSide => {
            tracing::debug!(
                action = action.label(),
                "device action handled by hook/HID layer"
            );
        }
    }
}

fn mouse_button_code(button: MouseButton) -> KeyCode {
    match button {
        MouseButton::Left => KeyCode::BTN_LEFT,
        MouseButton::Right => KeyCode::BTN_RIGHT,
        MouseButton::Middle => KeyCode::BTN_MIDDLE,
        MouseButton::Back => KeyCode::BTN_SIDE,
        MouseButton::Forward => KeyCode::BTN_EXTRA,
    }
}

/// The Linux chord for each named [`Shortcut`].
///
/// Parsed through [`KeyCombo`]'s existing, tested `FromStr` rather than
/// hand-built keycode lists — the table stays a flat, auditable list of
/// chord strings instead of a second modifier-encoding call site.
fn combo(shortcut: Shortcut) -> KeyCombo {
    let text = match shortcut {
        Shortcut::Copy => "Ctrl+C",
        Shortcut::Paste => "Ctrl+V",
        Shortcut::Cut => "Ctrl+X",
        Shortcut::Undo => "Ctrl+Z",
        // Ctrl+Shift+Z matches the macOS ⌘⇧Z convention (see `Shortcut::Redo`
        // doc on `Action`); Ctrl+Y is the GTK/LibreOffice convention and is
        // left to a `CustomShortcut` binding.
        Shortcut::Redo => "Ctrl+Shift+Z",
        Shortcut::SelectAll => "Ctrl+A",
        Shortcut::Find => "Ctrl+F",
        Shortcut::Save => "Ctrl+S",
        Shortcut::BrowserBack => "Alt+Left",
        Shortcut::BrowserForward => "Alt+Right",
        Shortcut::NewTab => "Ctrl+T",
        Shortcut::CloseTab => "Ctrl+W",
        Shortcut::ReopenTab => "Ctrl+Shift+T",
        Shortcut::NextTab => "Ctrl+Tab",
        Shortcut::PrevTab => "Ctrl+Shift+Tab",
        Shortcut::ReloadPage => "Ctrl+R",
    };
    super::parse_shortcut(text)
}

/// Press an already-resolved chord: a table lookup from [`combo`] or a
/// user-recorded [`Action::CustomShortcut`]/`WorkflowStep::PressKey`.
pub(super) fn press_combo(combo: &KeyCombo) {
    let Some(key) = hid_usage_to_linux(combo.key().code()) else {
        tracing::warn!(
            usage = combo.key().code(),
            "shortcut usage has no Linux mapping — press ignored"
        );
        return;
    };
    press_key(&modifiers_to_keycodes(combo), key);
}

/// Emit one edge for the physical keys whose ownership changed.
pub(super) fn hold_keys(keys: &[HeldKey], phase: KeyPhase) {
    let keys: Vec<_> = keys.iter().filter_map(|key| held_keycode(*key)).collect();
    if !keys.is_empty() {
        emit(&held_key_events(&keys, phase));
    }
}

/// MPRIS targets the running media player; XF86 volume keys go to the
/// system mixer (PulseAudio/PipeWire) which is what users expect.
fn dispatch_media(key: MediaKey) {
    match key {
        MediaKey::PlayPause => mpris_command("PlayPause"),
        MediaKey::NextTrack => mpris_command("Next"),
        MediaKey::PrevTrack => mpris_command("Previous"),
        MediaKey::VolumeUp => press_key(&[], KeyCode::KEY_VOLUMEUP),
        MediaKey::VolumeDown => press_key(&[], KeyCode::KEY_VOLUMEDOWN),
        MediaKey::Mute => press_key(&[], KeyCode::KEY_MUTE),
    }
}

/// Dispatch a window-manager or power [`NativeAction`]. `action` is only
/// used for its label in the "no Linux equivalent" debug log.
fn dispatch_native(action: &Action, native: NativeAction) {
    if hyprland_session() {
        tracing::debug!(
            desktop = std::env::var("XDG_CURRENT_DESKTOP")
                .ok()
                .as_deref()
                .unwrap_or(""),
            "Hyprland native table selected"
        );
        dispatch_hyprland_native(action, native);
        return;
    }
    dispatch_generic_linux_native(action, native);
}

fn dispatch_generic_linux_native(action: &Action, native: NativeAction) {
    match native {
        // On KDE, KWin's Overview effect via its global-shortcut component.
        // GNOME's overlay key toggles the Activities overview on a bare tap;
        // no other tested desktop binds Super alone the same way (KDE opens
        // KRunner), so the key only fires under GNOME. Activities shows every
        // window across every app, not just the frontmost app's — that is
        // MissionControl's contract, not AppExpose's, so AppExpose must not
        // share this arm without its own promised single-app scope.
        NativeAction::MissionControl => {
            if is_kde() {
                kwin_invoke_shortcut(action, "Overview");
            } else {
                gnome_key_or_skip(action, &[], KeyCode::KEY_LEFTMETA);
            }
        }
        // KWin's "Expose windows of current class" effect keeps the
        // single-app scope. GNOME has no stock single-app window-exposé
        // binding (Activities shows every app), so everywhere else skips
        // rather than substitute the wrong scope.
        NativeAction::AppExpose => {
            if is_kde() {
                kwin_invoke_shortcut(action, "ExposeClass");
            } else {
                tracing::debug!(
                    action = action.label(),
                    "no Linux equivalent — action skipped"
                );
            }
        }
        // KWin's show-desktop toggle on KDE; GNOME's default "Show desktop"
        // keybinding otherwise.
        NativeAction::ShowDesktop => {
            if is_kde() {
                kwin_toggle_show_desktop(action);
            } else {
                gnome_key_or_skip(action, &[KeyCode::KEY_LEFTMETA], KeyCode::KEY_D);
            }
        }
        // GNOME's default "Show Applications" keybinding.
        NativeAction::LaunchpadShow => {
            gnome_key_or_skip(action, &[KeyCode::KEY_LEFTMETA], KeyCode::KEY_A);
        }
        // On KDE, drive KWin's D-Bus API directly; elsewhere press the
        // desktop's own workspace chord (see `desktop_switch_mods`), which is
        // also what KDE falls back to when the KWin call is not handled.
        NativeAction::PreviousDesktop => {
            kwin_switch_desktop("previousDesktop").unwrap_or_else(|| {
                press_key(
                    desktop_switch_mods(current_desktop().as_deref()),
                    KeyCode::KEY_LEFT,
                );
            });
        }
        NativeAction::NextDesktop => {
            kwin_switch_desktop("nextDesktop").unwrap_or_else(|| {
                press_key(
                    desktop_switch_mods(current_desktop().as_deref()),
                    KeyCode::KEY_RIGHT,
                );
            });
        }
        // logind LockSession() via the system bus; falls back to Super+L.
        NativeAction::LockScreen => lock_screen(),
        NativeAction::Screenshot => press_key(&[], KeyCode::KEY_SYSRQ),
        // Print alone only opens the region selector on GNOME >= 42; other
        // desktops need an extra chord (see `capture_region_mods`).
        NativeAction::CaptureRegion => {
            press_key(
                &capture_region_mods(current_desktop().as_deref()),
                KeyCode::KEY_SYSRQ,
            );
        }
        // logind Suspend() via the system bus.
        NativeAction::Sleep => sleep_system(),
    }
}

fn dispatch_hyprland_native(action: &Action, native: NativeAction) {
    match native {
        NativeAction::MissionControl | NativeAction::AppExpose | NativeAction::ShowDesktop => {
            skip_unsupported_native(action);
        }
        NativeAction::LaunchpadShow | NativeAction::PreviousDesktop | NativeAction::NextDesktop => {
            if let Some((helper, fallback)) = hyprland_helper(native) {
                run_helper_or_chord(helper, fallback);
            }
        }
        NativeAction::LockScreen => lock_screen_hyprland(),
        NativeAction::Screenshot | NativeAction::CaptureRegion => {
            press_key(&[], KeyCode::KEY_SYSRQ);
        }
        NativeAction::Sleep => sleep_system(),
    }
}

fn skip_unsupported_native(action: &Action) {
    tracing::debug!(
        action = action.label(),
        "no Linux equivalent — action skipped"
    );
}

/// Hyprland compositor session. Gate is the instance signature only —
/// `XDG_CURRENT_DESKTOP` is logged for diagnostics and must not select the table.
fn hyprland_session() -> bool {
    hyprland_session_from_signature(std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().as_deref())
}

fn hyprland_session_from_signature(signature: Option<&str>) -> bool {
    signature.is_some_and(|value| !value.is_empty())
}

const HELPER_PREFIXES: [&str; 2] = ["/usr/bin", "/usr/local/bin"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HelperSpec {
    program: &'static str,
    args: &'static [&'static str],
    /// Arguments to run the same program with once more when `args` exits
    /// unsuccessfully, before the keyboard fallback.
    retry_args: Option<&'static [&'static str]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChordSpec {
    modifiers: &'static [KeyCode],
    key: KeyCode,
}

fn hyprland_helper(native: NativeAction) -> Option<(HelperSpec, ChordSpec)> {
    match native {
        NativeAction::LaunchpadShow => Some((
            HelperSpec {
                program: "omarchy-menu",
                args: &["toggle"],
                retry_args: None,
            },
            ChordSpec {
                modifiers: &[KeyCode::KEY_LEFTMETA],
                key: KeyCode::KEY_SPACE,
            },
        )),
        NativeAction::NextDesktop => Some((
            HelperSpec {
                program: "hyprctl",
                args: &["dispatch", "workspace", "e+1"],
                // A Lua config evaluates `dispatch`'s argument as Lua, so the
                // hyprlang form above fails there.
                retry_args: Some(&["dispatch", r#"hl.dsp.focus({ workspace = "e+1" })"#]),
            },
            ChordSpec {
                modifiers: &[KeyCode::KEY_LEFTMETA],
                key: KeyCode::KEY_TAB,
            },
        )),
        NativeAction::PreviousDesktop => Some((
            HelperSpec {
                program: "hyprctl",
                args: &["dispatch", "workspace", "e-1"],
                // A Lua config evaluates `dispatch`'s argument as Lua, so the
                // hyprlang form above fails there.
                retry_args: Some(&["dispatch", r#"hl.dsp.focus({ workspace = "e-1" })"#]),
            },
            ChordSpec {
                modifiers: &[KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTSHIFT],
                key: KeyCode::KEY_TAB,
            },
        )),
        _ => None,
    }
}

fn hyprland_lock_helper() -> HelperSpec {
    HelperSpec {
        program: "omarchy-system-lock",
        args: &[],
        retry_args: None,
    }
}

fn hyprland_lock_fallback_chord() -> ChordSpec {
    ChordSpec {
        modifiers: &[KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTCTRL],
        key: KeyCode::KEY_L,
    }
}

fn generic_linux_lock_fallback_chord() -> ChordSpec {
    ChordSpec {
        modifiers: &[KeyCode::KEY_LEFTMETA],
        key: KeyCode::KEY_L,
    }
}

fn run_helper_or_chord(helper: HelperSpec, fallback: ChordSpec) {
    if run_fixed_argv(helper, fallback) {
        return;
    }
    press_key(fallback.modifiers, fallback.key);
}

/// Spawn one allowlisted absolute helper. Never searches `PATH` and never
/// shells out through `/bin/sh -c` (that path is only for user
/// `RunShellCommand`). A concurrent request uses its keyboard fallback instead
/// of creating another process.
fn run_fixed_argv(helper: HelperSpec, fallback: ChordSpec) -> bool {
    let program = helper.program;
    let Some(path) = resolve_allowlisted(program) else {
        tracing::debug!(
            program,
            "Hyprland helper not in an allowlisted directory — using chord fallback"
        );
        return false;
    };
    if HELPER_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        tracing::debug!(
            program,
            "Hyprland helper already in flight — using chord fallback"
        );
        return false;
    }
    match Command::new(&path).args(helper.args).spawn() {
        Ok(child) => {
            std::thread::spawn(move || {
                if !wait_with_retry(child, &path, helper.retry_args) {
                    press_key(fallback.modifiers, fallback.key);
                }
                HELPER_IN_FLIGHT.store(false, Ordering::Release);
            });
            true
        }
        Err(error) => {
            HELPER_IN_FLIGHT.store(false, Ordering::Release);
            tracing::warn!(
                program = %path.display(),
                %error,
                "failed to spawn Hyprland helper — using chord fallback"
            );
            false
        }
    }
}

const HELPER_TIMEOUT: Duration = Duration::from_secs(2);
static HELPER_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Wait for `child`; when it fails, run `path` once more with `retry_args`.
/// `true` when either run succeeded.
fn wait_with_retry(child: Child, path: &Path, retry_args: Option<&[&str]>) -> bool {
    wait_for_helper(child)
        || retry_args.is_some_and(|args| {
            Command::new(path)
                .args(args)
                .spawn()
                .is_ok_and(wait_for_helper)
        })
}

/// Wait for one helper run; `false` when it failed, timed out, or could not be
/// waited on.
fn wait_for_helper(mut child: Child) -> bool {
    let deadline = Instant::now() + HELPER_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break true,
            Ok(Some(status)) => {
                tracing::debug!(
                    %status,
                    "Hyprland helper exited unsuccessfully"
                );
                break false;
            }
            Ok(None) if Instant::now() >= deadline => {
                tracing::warn!("Hyprland helper timed out");
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "failed while waiting for Hyprland helper"
                );
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    }
}

fn resolve_allowlisted(name: &str) -> Option<PathBuf> {
    resolve_allowlisted_under(name, &HELPER_PREFIXES)
}

fn resolve_allowlisted_under(name: &str, prefixes: &[&str]) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return None;
    }
    prefixes
        .iter()
        .map(|prefix| Path::new(prefix).join(name))
        .find(|path| path.is_file())
}

/// Press `mods`+`key` under GNOME; log the existing "no Linux equivalent"
/// skip everywhere else, since Super-based bindings vary by desktop.
fn gnome_key_or_skip(action: &Action, mods: &[KeyCode], key: KeyCode) {
    if is_gnome() {
        press_key(mods, key);
    } else {
        tracing::debug!(
            action = action.label(),
            "no Linux equivalent — action skipped"
        );
    }
}

fn is_gnome() -> bool {
    desktop_is_gnome(std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default())
}

/// The pure half of [`is_gnome`], taking the desktop string directly instead
/// of reading it from the process environment — so tests can drive it
/// without `std::env::set_var`, which cannot be scoped to just this test:
/// the process environment is process-wide, and a private test-only mutex
/// only serializes callers that take it, not every other reader (including
/// `is_gnome` itself, called from unrelated code running concurrently).
fn desktop_is_gnome(current_desktop: impl AsRef<str>) -> bool {
    current_desktop.as_ref().to_lowercase().contains("gnome")
}

/// Synthesise one scroll tick in direction `(dx, dy)`. Unit direction
/// (-1/0/1) scaled by the fixed relative-axis magnitude the four
/// `Scroll*`/`HorizontalScroll*` actions have always used.
fn dispatch_scroll(dx: i8, dy: i8) {
    post_scroll(action_scroll(dx, dy));
}

fn action_scroll(dx: i8, dy: i8) -> ScrollDelta {
    ScrollDelta::wheel_ticks(f64::from(dx) * 3.0, f64::from(dy) * 3.0)
}

/// Not implemented yet: unicode text has no uinput encoding without a keymap.
pub(super) fn type_text(text: &str) {
    tracing::warn!(
        chars = text.chars().count(),
        "TypeText injection is not implemented on Linux yet"
    );
}

pub(super) fn run_apple_script(_src: &str) {
    tracing::warn!("RunAppleScript is only supported on macOS");
}

pub(super) fn run_shell_command(cmd: &str) {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", cmd]);
    super::run_to_end(command, "shell command");
}

/// Settle time after creating the uinput device, before its first emit.
///
/// `/dev/uinput` creation is synchronous, but udev, libinput, and the display
/// server noticing the new event node and opening it are not — and an evdev
/// reader never sees events written before it opens the device. Emitting the
/// very first action right after creation races that pickup and is silently
/// dropped, with every later action working once the display server has
/// caught up (#1800).
const UINPUT_SETTLE: std::time::Duration = std::time::Duration::from_millis(250);

static VIRTUAL_INPUT: LazyLock<Option<Mutex<VirtualDevice>>> = LazyLock::new(|| {
    let device = build()
        .map_err(|e| tracing::warn!("failed to create uinput action device: {e}"))
        .ok()?;
    std::thread::sleep(UINPUT_SETTLE);
    Some(Mutex::new(device))
});

#[rustfmt::skip]
const KEY_CAPABILITIES: &[KeyCode] = &[
    // Letters
    KeyCode::KEY_A, KeyCode::KEY_B, KeyCode::KEY_C, KeyCode::KEY_D,
    KeyCode::KEY_E, KeyCode::KEY_F, KeyCode::KEY_G, KeyCode::KEY_H,
    KeyCode::KEY_I, KeyCode::KEY_J, KeyCode::KEY_K, KeyCode::KEY_L,
    KeyCode::KEY_M, KeyCode::KEY_N, KeyCode::KEY_O, KeyCode::KEY_P,
    KeyCode::KEY_Q, KeyCode::KEY_R, KeyCode::KEY_S, KeyCode::KEY_T,
    KeyCode::KEY_U, KeyCode::KEY_V, KeyCode::KEY_W, KeyCode::KEY_X,
    KeyCode::KEY_Y, KeyCode::KEY_Z,
    // Digits
    KeyCode::KEY_0, KeyCode::KEY_1, KeyCode::KEY_2, KeyCode::KEY_3,
    KeyCode::KEY_4, KeyCode::KEY_5, KeyCode::KEY_6, KeyCode::KEY_7,
    KeyCode::KEY_8, KeyCode::KEY_9,
    // Punctuation / symbols
    KeyCode::KEY_MINUS,      KeyCode::KEY_EQUAL,   KeyCode::KEY_LEFTBRACE,
    KeyCode::KEY_RIGHTBRACE, KeyCode::KEY_BACKSLASH, KeyCode::KEY_SEMICOLON,
    KeyCode::KEY_APOSTROPHE, KeyCode::KEY_GRAVE,   KeyCode::KEY_COMMA,
    KeyCode::KEY_DOT,        KeyCode::KEY_SLASH,
    // Navigation / editing
    KeyCode::KEY_LEFT,  KeyCode::KEY_RIGHT, KeyCode::KEY_UP,       KeyCode::KEY_DOWN,
    KeyCode::KEY_HOME,  KeyCode::KEY_END,   KeyCode::KEY_PAGEUP,   KeyCode::KEY_PAGEDOWN,
    KeyCode::KEY_TAB,   KeyCode::KEY_ENTER, KeyCode::KEY_BACKSPACE, KeyCode::KEY_DELETE,
    KeyCode::KEY_ESC,   KeyCode::KEY_SPACE, KeyCode::KEY_INSERT,
    // Keypad
    KeyCode::KEY_KP0, KeyCode::KEY_KP1, KeyCode::KEY_KP2, KeyCode::KEY_KP3,
    KeyCode::KEY_KP4, KeyCode::KEY_KP5, KeyCode::KEY_KP6, KeyCode::KEY_KP7,
    KeyCode::KEY_KP8, KeyCode::KEY_KP9,
    KeyCode::KEY_KPSLASH, KeyCode::KEY_KPASTERISK, KeyCode::KEY_KPMINUS, KeyCode::KEY_KPPLUS,
    KeyCode::KEY_KPENTER, KeyCode::KEY_KPDOT,      KeyCode::KEY_KPEQUAL,
    // Modifiers (KEY_LEFTMETA used by LockScreen Super+L and Hyprland Super+Ctrl+L)
    KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_LEFTALT, KeyCode::KEY_LEFTMETA,
    // Function keys
    KeyCode::KEY_F1,  KeyCode::KEY_F2,  KeyCode::KEY_F3,  KeyCode::KEY_F4,
    KeyCode::KEY_F5,  KeyCode::KEY_F6,  KeyCode::KEY_F7,  KeyCode::KEY_F8,
    KeyCode::KEY_F9,  KeyCode::KEY_F10, KeyCode::KEY_F11, KeyCode::KEY_F12,
    KeyCode::KEY_F13, KeyCode::KEY_F14, KeyCode::KEY_F15, KeyCode::KEY_F16,
    KeyCode::KEY_F17, KeyCode::KEY_F18, KeyCode::KEY_F19, KeyCode::KEY_F20,
    // System
    KeyCode::KEY_SYSRQ,
    // Multimedia
    KeyCode::KEY_PLAYPAUSE, KeyCode::KEY_NEXTSONG, KeyCode::KEY_PREVIOUSSONG,
    KeyCode::KEY_VOLUMEUP,  KeyCode::KEY_VOLUMEDOWN, KeyCode::KEY_MUTE,
    // Mouse buttons (injected as EV_KEY with BTN_* codes). The side pair
    // must be registered here or the kernel silently drops their events.
    KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE,
    KeyCode::BTN_SIDE, KeyCode::BTN_EXTRA,
];

fn build() -> io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::default();
    for &k in KEY_CAPABILITIES {
        keys.insert(k);
    }

    // Only scroll axes: the device never emits cursor movement, so leaving
    // out REL_X/REL_Y keeps libinput from classifying it as a pointer —
    // which can otherwise cause injected key/wheel events to be grabbed by
    // pointer-grabbing X11 clients or routed oddly by some Wayland compositors.
    let mut axes = AttributeSet::<RelativeAxisCode>::default();
    for a in [
        RelativeAxisCode::REL_WHEEL,
        RelativeAxisCode::REL_HWHEEL,
        RelativeAxisCode::REL_WHEEL_HI_RES,
        RelativeAxisCode::REL_HWHEEL_HI_RES,
    ] {
        axes.insert(a);
    }

    crate::uinput::builder(crate::uinput::Device::ActionInjector)?
        .with_keys(&keys)?
        .with_relative_axes(&axes)?
        .build()
}

fn emit(events: &[InputEvent]) {
    if let Some(m) = &*VIRTUAL_INPUT {
        if let Ok(mut guard) = m.lock() {
            if let Err(e) = guard.emit(events) {
                tracing::warn!("uinput action emit failed: {e}");
            }
        } else {
            tracing::warn!("uinput action device mutex poisoned");
        }
    } else {
        // Device creation failed at init; already logged once in LazyLock.
        tracing::debug!("uinput action device unavailable — action skipped");
    }
}

fn syn() -> InputEvent {
    InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0)
}

fn key_ev(code: KeyCode, value: i32) -> InputEvent {
    InputEvent::new(EventType::KEY.0, code.0, value)
}

fn rel_ev(axis: RelativeAxisCode, value: i32) -> InputEvent {
    InputEvent::new(EventType::RELATIVE.0, axis.0, value)
}

/// Inject modifier-down + key-down in one SYN frame, then key-up +
/// modifier-up in a second SYN frame.
///
/// Two separate frames give the kernel distinct timestamps for press and
/// release, which matches what the kernel `uinput` docs show and avoids
/// toolkits treating a zero-duration event as invalid.
///
/// A modifier a held chord keeps down on the device gets neither edge. The
/// kernel drops the repeated press, but the release would lift the held
/// chord's modifier while that chord is still held (#2413).
fn press_key(mods: &[KeyCode], key: KeyCode) {
    super::with_held_output(|held| {
        let mods = unheld_modifiers(mods, held);
        emit(&key_phase_events(&mods, key, KeyPhase::Down));
        emit(&key_phase_events(&mods, key, KeyPhase::Up));
    });
}

/// The keys of `mods` no held chord keeps down on the device.
fn unheld_modifiers(mods: &[KeyCode], held: &HeldOutput) -> Vec<KeyCode> {
    let held: Vec<KeyCode> = [
        HeldKey::Control,
        HeldKey::Shift,
        HeldKey::Alt,
        HeldKey::Super,
    ]
    .into_iter()
    .filter(|&key| held.owns(key))
    .filter_map(held_keycode)
    .collect();
    mods.iter()
        .copied()
        .filter(|code| !held.contains(code))
        .collect()
}

/// Build one `SYN_REPORT` frame. Down order is modifiers then key; up order
/// is the exact reverse so the ordinary key never escapes as an unmodified
/// release.
fn key_phase_events(mods: &[KeyCode], key: KeyCode, phase: KeyPhase) -> Vec<InputEvent> {
    let mut keys = Vec::with_capacity(mods.len() + 1);
    keys.extend_from_slice(mods);
    keys.push(key);
    held_key_events(&keys, phase)
}

fn held_key_events(keys: &[KeyCode], phase: KeyPhase) -> Vec<InputEvent> {
    let mut events = Vec::with_capacity(keys.len() + 1);
    match phase {
        KeyPhase::Down => {
            events.extend(keys.iter().map(|key| key_ev(*key, 1)));
        }
        KeyPhase::Up => {
            events.extend(keys.iter().rev().map(|key| key_ev(*key, 0)));
        }
    }
    events.push(syn());
    events
}

/// Inject a button-down in one SYN frame and button-up in a second.
fn click(button: KeyCode) {
    emit(&[key_ev(button, 1), syn()]);
    emit(&[key_ev(button, 0), syn()]);
}

pub(super) fn post_scroll(delta: ScrollDelta) {
    let ScrollDelta::WheelTicks { .. } = delta else {
        tracing::debug!("pixel scroll output is unsupported on Linux");
        return;
    };
    let Ok(mut output) = SCROLL_OUTPUT.lock() else {
        tracing::warn!("Linux scroll quantizer mutex poisoned");
        return;
    };
    let events = scroll_events(&mut output, delta);
    drop(output);
    if !events.is_empty() {
        emit(&events);
    }
}

/// One `SYN_REPORT` frame carrying `delta` on the hi-res and legacy axes, or
/// nothing while the quantizers hold less than one unit.
fn scroll_events(output: &mut ScrollOutput, delta: ScrollDelta) -> Vec<InputEvent> {
    let high_resolution = output
        .high_resolution
        .quantize(delta, HIGH_RES_UNITS_PER_TICK);
    let legacy = output.legacy.quantize(delta, 1.0);
    let mut events = Vec::with_capacity(5);
    push_scroll_axes(
        &mut events,
        high_resolution,
        RelativeAxisCode::REL_HWHEEL_HI_RES,
        RelativeAxisCode::REL_WHEEL_HI_RES,
    );
    push_scroll_axes(
        &mut events,
        legacy,
        RelativeAxisCode::REL_HWHEEL,
        RelativeAxisCode::REL_WHEEL,
    );
    if !events.is_empty() {
        events.push(syn());
    }
    events
}

fn push_scroll_axes(
    events: &mut Vec<InputEvent>,
    delta: QuantizedScroll,
    horizontal: RelativeAxisCode,
    vertical: RelativeAxisCode,
) {
    if delta.x != 0 {
        events.push(rel_ev(horizontal, delta.x));
    }
    if delta.y != 0 {
        events.push(rel_ev(vertical, delta.y));
    }
}

/// Force the virtual device to initialise (if it hasn't already) and return
/// its `/dev/input/eventN` node path.
///
/// Uses `VirtualDevice::enumerate_dev_nodes()` which returns the correct
/// `/dev/input/eventN` path directly. Returns `None` if the device couldn't
/// be created or if the node hasn't appeared yet (udev typically creates it
/// within a few milliseconds of the `ioctl`).
pub(super) fn device_node() -> Option<std::path::PathBuf> {
    // Touch the LazyLock to force initialisation.
    let _ = &*VIRTUAL_INPUT;
    // Give udev a moment to create the /dev node.
    std::thread::sleep(std::time::Duration::from_millis(150));
    if let Some(m) = &*VIRTUAL_INPUT
        && let Ok(mut guard) = m.lock()
    {
        return guard.enumerate_dev_nodes_blocking().ok()?.flatten().next();
    }
    None
}

/// Convert a [`KeyCombo`] modifier bitmask
/// to the evdev keys to hold.
///
/// macOS Cmd (`MOD_CMD`) and Ctrl (`MOD_CTRL`) both map to `KEY_LEFTCTRL`;
/// the bitwise-OR check deduplicates them so at most one Ctrl is pushed.
/// Order is canonical: Ctrl → Shift → Alt.
fn modifiers_to_keycodes(combo: &openlogi_core::binding::KeyCombo) -> Vec<KeyCode> {
    let mut modifiers = Vec::new();
    if combo.has_command() || combo.has_control() {
        modifiers.push(KeyCode::KEY_LEFTCTRL);
    }
    if combo.has_shift() {
        modifiers.push(KeyCode::KEY_LEFTSHIFT);
    }
    if combo.has_option() {
        modifiers.push(KeyCode::KEY_LEFTALT);
    }
    if combo.has_super() {
        modifiers.push(KeyCode::KEY_LEFTMETA);
    }
    modifiers
}

fn held_keycode(key: HeldKey) -> Option<KeyCode> {
    match key {
        HeldKey::Control => Some(KeyCode::KEY_LEFTCTRL),
        HeldKey::Shift => Some(KeyCode::KEY_LEFTSHIFT),
        HeldKey::Alt => Some(KeyCode::KEY_LEFTALT),
        HeldKey::Super => Some(KeyCode::KEY_LEFTMETA),
        HeldKey::Key(usage) => {
            let key = hid_usage_to_linux(usage.code());
            if key.is_none() {
                tracing::warn!(
                    usage = usage.code(),
                    "held shortcut usage has no Linux mapping — edge ignored"
                );
            }
            key
        }
    }
}

/// Map a platform-neutral USB HID keyboard usage to evdev.
fn hid_usage_to_linux(usage: u8) -> Option<KeyCode> {
    const LETTERS: [KeyCode; 26] = [
        KeyCode::KEY_A,
        KeyCode::KEY_B,
        KeyCode::KEY_C,
        KeyCode::KEY_D,
        KeyCode::KEY_E,
        KeyCode::KEY_F,
        KeyCode::KEY_G,
        KeyCode::KEY_H,
        KeyCode::KEY_I,
        KeyCode::KEY_J,
        KeyCode::KEY_K,
        KeyCode::KEY_L,
        KeyCode::KEY_M,
        KeyCode::KEY_N,
        KeyCode::KEY_O,
        KeyCode::KEY_P,
        KeyCode::KEY_Q,
        KeyCode::KEY_R,
        KeyCode::KEY_S,
        KeyCode::KEY_T,
        KeyCode::KEY_U,
        KeyCode::KEY_V,
        KeyCode::KEY_W,
        KeyCode::KEY_X,
        KeyCode::KEY_Y,
        KeyCode::KEY_Z,
    ];
    const DIGITS: [KeyCode; 10] = [
        KeyCode::KEY_1,
        KeyCode::KEY_2,
        KeyCode::KEY_3,
        KeyCode::KEY_4,
        KeyCode::KEY_5,
        KeyCode::KEY_6,
        KeyCode::KEY_7,
        KeyCode::KEY_8,
        KeyCode::KEY_9,
        KeyCode::KEY_0,
    ];
    const FUNCTIONS: [KeyCode; 20] = [
        KeyCode::KEY_F1,
        KeyCode::KEY_F2,
        KeyCode::KEY_F3,
        KeyCode::KEY_F4,
        KeyCode::KEY_F5,
        KeyCode::KEY_F6,
        KeyCode::KEY_F7,
        KeyCode::KEY_F8,
        KeyCode::KEY_F9,
        KeyCode::KEY_F10,
        KeyCode::KEY_F11,
        KeyCode::KEY_F12,
        KeyCode::KEY_F13,
        KeyCode::KEY_F14,
        KeyCode::KEY_F15,
        KeyCode::KEY_F16,
        KeyCode::KEY_F17,
        KeyCode::KEY_F18,
        KeyCode::KEY_F19,
        KeyCode::KEY_F20,
    ];
    match usage {
        0x04..=0x1d => LETTERS.get(usize::from(usage - 0x04)).copied(),
        0x1e..=0x27 => DIGITS.get(usize::from(usage - 0x1e)).copied(),
        0x3a..=0x45 => FUNCTIONS.get(usize::from(usage - 0x3a)).copied(),
        0x68..=0x6f => FUNCTIONS.get(usize::from(usage - 0x68 + 12)).copied(),
        0x28 => Some(KeyCode::KEY_ENTER),
        0x29 => Some(KeyCode::KEY_ESC),
        0x2a => Some(KeyCode::KEY_BACKSPACE),
        0x2b => Some(KeyCode::KEY_TAB),
        0x2c => Some(KeyCode::KEY_SPACE),
        0x2d => Some(KeyCode::KEY_MINUS),
        0x2e => Some(KeyCode::KEY_EQUAL),
        0x2f => Some(KeyCode::KEY_LEFTBRACE),
        0x30 => Some(KeyCode::KEY_RIGHTBRACE),
        0x31 => Some(KeyCode::KEY_BACKSLASH),
        0x33 => Some(KeyCode::KEY_SEMICOLON),
        0x34 => Some(KeyCode::KEY_APOSTROPHE),
        0x35 => Some(KeyCode::KEY_GRAVE),
        0x36 => Some(KeyCode::KEY_COMMA),
        0x37 => Some(KeyCode::KEY_DOT),
        0x38 => Some(KeyCode::KEY_SLASH),
        0x46 => Some(KeyCode::KEY_SYSRQ),
        0x49 => Some(KeyCode::KEY_INSERT),
        0x4a => Some(KeyCode::KEY_HOME),
        0x4b => Some(KeyCode::KEY_PAGEUP),
        0x4c => Some(KeyCode::KEY_DELETE),
        0x4d => Some(KeyCode::KEY_END),
        0x4e => Some(KeyCode::KEY_PAGEDOWN),
        0x4f => Some(KeyCode::KEY_RIGHT),
        0x50 => Some(KeyCode::KEY_LEFT),
        0x51 => Some(KeyCode::KEY_DOWN),
        0x52 => Some(KeyCode::KEY_UP),
        _ => hid_keypad_usage_to_linux(usage),
    }
}

/// Map a keypad USB HID usage to evdev.
fn hid_keypad_usage_to_linux(usage: u8) -> Option<KeyCode> {
    const KEYPAD_DIGITS: [KeyCode; 10] = [
        KeyCode::KEY_KP1,
        KeyCode::KEY_KP2,
        KeyCode::KEY_KP3,
        KeyCode::KEY_KP4,
        KeyCode::KEY_KP5,
        KeyCode::KEY_KP6,
        KeyCode::KEY_KP7,
        KeyCode::KEY_KP8,
        KeyCode::KEY_KP9,
        KeyCode::KEY_KP0,
    ];
    match usage {
        0x54 => Some(KeyCode::KEY_KPSLASH),
        0x55 => Some(KeyCode::KEY_KPASTERISK),
        0x56 => Some(KeyCode::KEY_KPMINUS),
        0x57 => Some(KeyCode::KEY_KPPLUS),
        0x58 => Some(KeyCode::KEY_KPENTER),
        0x59..=0x62 => KEYPAD_DIGITS.get(usize::from(usage - 0x59)).copied(),
        0x63 => Some(KeyCode::KEY_KPDOT),
        0x67 => Some(KeyCode::KEY_KPEQUAL),
        _ => None,
    }
}

// ── D-Bus helpers ────────────────────────────────────────────────────────

static SESSION_BUS: LazyLock<Option<DbusConn>> = LazyLock::new(|| {
    DbusConn::session()
        .map_err(|e| tracing::warn!("D-Bus session bus unavailable: {e}"))
        .ok()
});

static SYSTEM_BUS: LazyLock<Option<DbusConn>> = LazyLock::new(|| {
    DbusConn::system()
        .map_err(|e| tracing::warn!("D-Bus system bus unavailable: {e}"))
        .ok()
});

/// Lock the session identified by `$XDG_SESSION_ID` via logind. Returns
/// `true` when the D-Bus call succeeded. Skips the bus entirely when the
/// session id is unset so we never lock every session on the machine.
fn try_logind_lock() -> bool {
    let (Some(conn), Ok(id)) = (SYSTEM_BUS.as_ref(), std::env::var("XDG_SESSION_ID")) else {
        return false;
    };
    match conn.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "LockSession",
        &(id.as_str(),),
    ) {
        Ok(_) => {
            tracing::debug!("LockScreen via logind");
            true
        }
        Err(e) => {
            tracing::warn!("logind LockSession failed: {e}");
            false
        }
    }
}

/// Lock the screen via logind `LockSession($XDG_SESSION_ID)` on the system
/// bus, falling back to Super+L.
///
/// Super+L covers non-systemd systems and the no-session-id case on GNOME/KDE.
fn lock_screen() {
    if try_logind_lock() {
        return;
    }
    // Super+L is the standard lock shortcut on GNOME and KDE.
    tracing::debug!("LockScreen via Super+L key combo");
    let chord = generic_linux_lock_fallback_chord();
    press_key(chord.modifiers, chord.key);
}

/// Hyprland lock: `omarchy-system-lock`, then Super+Ctrl+L.
///
/// Do not call logind `LockSession` here. A successful D-Bus reply only
/// signals the session; Hyprland does not listen, so treating OK as locked
/// skips the Omarchy helper and leaves the screen unlocked. Never Super+L —
/// that chord toggles workspace layout on Omarchy.
fn lock_screen_hyprland() {
    let helper = hyprland_lock_helper();
    run_helper_or_chord(helper, hyprland_lock_fallback_chord());
}

/// `$XDG_CURRENT_DESKTOP`, lowercased, or `None` if unset.
fn current_desktop() -> Option<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .map(|d| d.to_lowercase())
}

/// The extra modifiers Print needs to open the region selector instead of
/// taking a full-screen shot, chosen from the (colon-separated)
/// `$XDG_CURRENT_DESKTOP` value.
///
/// GNOME >= 42 already opens the interactive selector on a bare Print, and
/// that is what an unset or unrecognised desktop keeps. Cinnamon, MATE and
/// XFCE bind region capture to Shift+Print; KDE Plasma binds it to
/// Meta+Shift+Print.
fn capture_region_mods(desktop: Option<&str>) -> Vec<KeyCode> {
    let Some(desktop) = desktop else {
        return Vec::new();
    };
    let mut desktops = desktop.split(':');
    if desktops.clone().any(|d| d == "kde") {
        vec![KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTSHIFT]
    } else if desktops.any(|d| matches!(d, "x-cinnamon" | "cinnamon" | "mate" | "xfce")) {
        vec![KeyCode::KEY_LEFTSHIFT]
    } else {
        Vec::new()
    }
}

/// The modifiers that turn ←/→ into the previous/next-workspace chord, chosen
/// from the (colon-separated) `$XDG_CURRENT_DESKTOP` value.
///
/// Ctrl+Alt is GNOME's stock binding, and what an unset or unrecognised
/// desktop keeps. COSMIC and KDE Plasma (KWin's "Switch One Desktop to the
/// Left/Right") bind Super+Ctrl+←/→ instead and leave Ctrl+Alt+←/→ unbound.
fn desktop_switch_mods(desktop: Option<&str>) -> &'static [KeyCode] {
    if desktop.is_some_and(|desktop| desktop.split(':').any(|d| matches!(d, "cosmic" | "kde"))) {
        &[KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTCTRL]
    } else {
        &[KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTALT]
    }
}

/// Suspend the system via logind's `Suspend()` on the system bus. The
/// `false` argument declines the "interactive" polkit prompt — if the
/// session isn't allowed to suspend, the call fails and is logged rather
/// than popping an authentication dialog from a background agent.
fn sleep_system() {
    let Some(conn) = SYSTEM_BUS.as_ref() else {
        tracing::warn!("no system bus — Sleep skipped");
        return;
    };
    match conn.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Suspend",
        &(false,),
    ) {
        Ok(_) => tracing::debug!("Sleep via logind Suspend"),
        Err(e) => tracing::warn!("logind Suspend failed: {e}"),
    }
}

fn is_kde() -> bool {
    current_desktop().is_some_and(|d| d.contains("kde"))
}

/// The KWin session bus, but only on KDE. KDE is identified by the XDG_CURRENT_DESKTOP
/// environment variable
fn kwin_bus() -> Option<&'static DbusConn> {
    if !is_kde() {
        return None;
    }
    SESSION_BUS.as_ref().or_else(|| {
        tracing::warn!("KDE session but no D-Bus session bus — KWin action skipped");
        None
    })
}

/// Trigger a named KWin effect (`Overview`, `ExposeClass`, …) through the
/// KDE global-shortcut component. No-op with a debug log off KDE.
fn kwin_invoke_shortcut(action: &Action, effect: &str) {
    let Some(conn) = kwin_bus() else {
        tracing::debug!(
            action = action.label(),
            "only implemented for KDE — action skipped"
        );
        return;
    };
    match conn.call_method(
        Some("org.kde.kglobalaccel"),
        "/component/kwin",
        Some("org.kde.kglobalaccel.Component"),
        "invokeShortcut",
        &(effect,),
    ) {
        Ok(_) => tracing::debug!(effect, "invoked KWin shortcut"),
        Err(e) => tracing::warn!("KWin invokeShortcut({effect}) failed: {e}"),
    }
}

/// Held across the read-then-write in [`kwin_toggle_show_desktop`]: a button
/// press and an Actions Ring selection run on different threads, and two
/// interleaved toggles would otherwise both read the same state and collapse
/// into one.
static SHOW_DESKTOP_TOGGLE: Mutex<()> = Mutex::new(());

/// Toggle KWin's "show desktop" state, reading the current value first so the
/// action mirrors the native toggle. No-op with a debug log off KDE.
fn kwin_toggle_show_desktop(action: &Action) {
    let Some(conn) = kwin_bus() else {
        tracing::debug!(
            action = action.label(),
            "only implemented for KDE — action skipped"
        );
        return;
    };
    let _toggle = SHOW_DESKTOP_TOGGLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let showing = match conn.call_method(
        Some("org.kde.KWin"),
        "/KWin",
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &("org.kde.KWin", "showingDesktop"),
    ) {
        Ok(reply) => match reply.body().deserialize::<zbus::zvariant::Value<'_>>() {
            Ok(value) => match value.downcast::<bool>() {
                Ok(showing) => showing,
                Err(e) => {
                    tracing::warn!("KWin showingDesktop decode failed: {e}");
                    return;
                }
            },
            Err(e) => {
                tracing::warn!("KWin showingDesktop decode failed: {e}");
                return;
            }
        },
        Err(e) => {
            tracing::warn!("KWin showingDesktop query failed: {e}");
            return;
        }
    };
    match conn.call_method(
        Some("org.kde.KWin"),
        "/KWin",
        Some("org.kde.KWin"),
        "showDesktop",
        &(!showing,),
    ) {
        Ok(_) => tracing::debug!(showing = !showing, "toggled KWin show-desktop"),
        Err(e) => tracing::warn!("KWin showDesktop failed: {e}"),
    }
}

/// Call a KWin virtual-desktop navigation method (`previousDesktop` /
/// `nextDesktop`). Returns `None` when the action was not handled — off KDE,
/// or when the D-Bus call failed — so the caller can fall back to a key combo.
fn kwin_switch_desktop(method: &str) -> Option<()> {
    let conn = kwin_bus()?;
    match conn.call_method(
        Some("org.kde.KWin"),
        "/KWin",
        Some("org.kde.KWin"),
        method,
        &(),
    ) {
        Ok(_) => {
            tracing::debug!(method, "switched virtual desktop via KWin");
            Some(())
        }
        Err(e) => {
            tracing::warn!("KWin {method} failed: {e}");
            None
        }
    }
}

/// How long a media key waits for the players to report their
/// `PlaybackStatus`. A player that has not answered by then counts as unknown,
/// so one hung idle app cannot hold the command up.
const MPRIS_STATUS_DEADLINE: Duration = Duration::from_millis(250);

/// Send `command` to the MPRIS player in use (see [`pick_player`]), falling
/// back to the corresponding XF86 multimedia key when no player is clearly the
/// one in use, so the desktop's media-key daemon picks it. When a player is
/// chosen but the call fails, the fallback is suppressed to avoid
/// double-toggling (the player likely handles the XF86 key too).
///
/// The bus calls run on their own thread, in press order, so a slow player
/// never holds up the button worker that dispatched the action.
fn mpris_command(command: &'static str) {
    if !MEDIA_QUEUE
        .as_ref()
        .is_some_and(|queue| queue.push(command))
    {
        run_mpris_command(command);
    }
}

static MEDIA_QUEUE: LazyLock<Option<MediaQueue>> =
    LazyLock::new(|| MediaQueue::spawn(run_mpris_command));

/// Wait up to `timeout` for every media command queued so far to finish, for
/// short-lived callers such as the `inject_action` example that would
/// otherwise exit before the command reaches the player.
pub(super) fn flush_media(timeout: Duration) {
    if let Some(queue) = MEDIA_QUEUE.as_ref()
        && !queue.flush(timeout)
    {
        tracing::warn!("media commands still running after {timeout:?}");
    }
}

enum MediaJob {
    Command(&'static str),
    Flush(mpsc::SyncSender<()>),
}

/// A worker thread that runs media commands one at a time, in order.
struct MediaQueue(Mutex<mpsc::Sender<MediaJob>>);

impl MediaQueue {
    fn spawn(run: impl Fn(&'static str) + Send + 'static) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<MediaJob>();
        std::thread::Builder::new()
            .name("openlogi-mpris".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        MediaJob::Command(command) => run(command),
                        MediaJob::Flush(done) => drop(done.send(())),
                    }
                }
            })
            .map_err(|e| tracing::warn!("MPRIS worker failed to start: {e}"))
            .ok()?;
        Some(Self(Mutex::new(tx)))
    }

    fn send(&self, job: MediaJob) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send(job)
            .is_ok()
    }

    fn push(&self, command: &'static str) -> bool {
        self.send(MediaJob::Command(command))
    }

    /// Whether every command queued before this call finished within `timeout`.
    fn flush(&self, timeout: Duration) -> bool {
        let (done, finished) = mpsc::sync_channel(1);
        self.send(MediaJob::Flush(done)) && finished.recv_timeout(timeout).is_ok()
    }
}

fn run_mpris_command(command: &'static str) {
    let sent = SESSION_BUS.as_ref().and_then(|conn| {
        try_mpris_command(&SessionMpris(conn.clone()), command, MPRIS_STATUS_DEADLINE)
    });
    if sent.is_none() {
        let fallback = match command {
            "PlayPause" => KeyCode::KEY_PLAYPAUSE,
            "Next" => KeyCode::KEY_NEXTSONG,
            "Previous" => KeyCode::KEY_PREVIOUSSONG,
            _ => return,
        };
        press_key(&[], fallback);
    }
}

/// The session-bus calls a media key makes, so tests can stand in for the bus.
trait MprisBus: Clone + Send + 'static {
    /// Every name on the bus, or `None` when the bus does not answer.
    fn names(&self) -> Option<Vec<String>>;
    /// A player's `PlaybackStatus` (`Playing`, `Paused` or `Stopped`), or
    /// `None` when it does not answer.
    fn playback_status(&self, player: &str) -> Option<String>;
    /// Call `command` on `player`'s `org.mpris.MediaPlayer2.Player`.
    fn send(&self, player: &str, command: &str) -> Result<(), String>;
}

#[derive(Clone)]
struct SessionMpris(DbusConn);

impl MprisBus for SessionMpris {
    fn names(&self) -> Option<Vec<String>> {
        let reply = self
            .0
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "ListNames",
                &(),
            )
            .ok()?;
        reply.body().deserialize::<Vec<String>>().ok()
    }

    fn playback_status(&self, player: &str) -> Option<String> {
        let reply = self
            .0
            .call_method(
                Some(player),
                "/org/mpris/MediaPlayer2",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.mpris.MediaPlayer2.Player", "PlaybackStatus"),
            )
            .ok()?;
        let body = reply.body();
        let value = body.deserialize::<zbus::zvariant::Value<'_>>().ok()?;
        value.downcast::<String>().ok()
    }

    fn send(&self, player: &str, command: &str) -> Result<(), String> {
        self.0
            .call_method(
                Some(player),
                "/org/mpris/MediaPlayer2",
                Some("org.mpris.MediaPlayer2.Player"),
                command,
                &(),
            )
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

/// Send `command` to the player [`pick_player`] chooses. `None` means no
/// player was chosen and the caller should press the XF86 key instead.
fn try_mpris_command(bus: &impl MprisBus, command: &str, deadline: Duration) -> Option<()> {
    let names: Vec<String> = bus
        .names()?
        .into_iter()
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .collect();
    let players = playback_statuses(bus, names, deadline);
    let Some(player) = pick_player(&players) else {
        tracing::debug!(
            players = players.len(),
            "no MPRIS player clearly in use — {command} via XF86 key fallback"
        );
        return None;
    };
    match bus.send(player, command) {
        Ok(()) => tracing::debug!("MPRIS {command} via {player}"),
        // Player was identified — suppress XF86 fallback to avoid
        // double-toggling if the player also handles multimedia keys.
        Err(e) => tracing::warn!("MPRIS {command} on {player} failed: {e}"),
    }
    Some(())
}

/// Ask every player for its `PlaybackStatus` at once and wait at most
/// `deadline` for the answers; a player that has not answered counts as
/// unknown. A late answer is dropped by its own thread.
fn playback_statuses<B: MprisBus>(
    bus: &B,
    names: Vec<String>,
    deadline: Duration,
) -> Vec<(String, Option<String>)> {
    let (tx, rx) = mpsc::channel();
    for (index, name) in names.iter().enumerate() {
        let (bus, name, tx) = (bus.clone(), name.clone(), tx.clone());
        let spawned = std::thread::Builder::new()
            .name("openlogi-mpris-status".into())
            .spawn(move || drop(tx.send((index, bus.playback_status(&name)))));
        if let Err(e) = spawned {
            tracing::debug!("MPRIS status query not started: {e}");
        }
    }
    drop(tx);
    let mut statuses = vec![None; names.len()];
    let until = Instant::now() + deadline;
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok((index, status)) => statuses[index] = status,
            // Timeout, or every query has answered.
            Err(_) => break,
        }
    }
    names.into_iter().zip(statuses).collect()
}

/// The player a media key should reach, from `(bus name, PlaybackStatus)`:
/// the first one playing, else the only paused one, else the only player.
/// `ListNames` order is arbitrary, so with several paused or stopped players
/// there is no telling which one is in use: `None` hands the key to the
/// desktop, which tracks the last-used player.
fn pick_player(players: &[(String, Option<String>)]) -> Option<&str> {
    let named = |status: &str| {
        players
            .iter()
            .filter(|(_, s)| s.as_deref() == Some(status))
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
    };
    if let Some(playing) = named("Playing").first() {
        return Some(playing);
    }
    if let [only] = named("Paused")[..] {
        return Some(only);
    }
    match players {
        [(only, _)] => Some(only.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use evdev::{KeyCode, RelativeAxisCode};
    use openlogi_core::binding::{HeldKeys, KeyCombo, KeyboardUsage, NativeAction, Shortcut};

    use super::{
        HELPER_PREFIXES, KEY_CAPABILITIES, MediaQueue, MprisBus, ScrollOutput, action_scroll,
        capture_region_mods, combo, desktop_switch_mods, generic_linux_lock_fallback_chord,
        hid_usage_to_linux, hyprland_helper, hyprland_lock_fallback_chord, hyprland_lock_helper,
        hyprland_session_from_signature, key_ev, key_phase_events, modifiers_to_keycodes,
        pick_player, rel_ev, resolve_allowlisted_under, scroll_events, syn, try_mpris_command,
        unheld_modifiers, wait_with_retry,
    };
    use crate::inject::{HeldChordKind, HeldOutput, KeyPhase};

    fn players(list: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        list.iter()
            .map(|(n, s)| (format!("org.mpris.MediaPlayer2.{n}"), s.map(str::to_owned)))
            .collect()
    }

    /// A session bus with scripted players: name, `PlaybackStatus` (`None`
    /// fails the property read) and how long the status query takes.
    #[derive(Clone)]
    struct FakeBus {
        players: std::sync::Arc<Vec<(&'static str, Option<&'static str>, std::time::Duration)>>,
        sent: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    impl FakeBus {
        fn new(players: &[(&'static str, Option<&'static str>, u64)]) -> Self {
            Self {
                players: std::sync::Arc::new(
                    players
                        .iter()
                        .map(|&(n, s, ms)| (n, s, std::time::Duration::from_millis(ms)))
                        .collect(),
                ),
                sent: std::sync::Arc::default(),
            }
        }

        fn sent(&self) -> Vec<(String, String)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl MprisBus for FakeBus {
        fn names(&self) -> Option<Vec<String>> {
            let mut names = vec!["org.freedesktop.Notifications".to_owned()];
            names.extend(
                self.players
                    .iter()
                    .map(|(n, ..)| format!("org.mpris.MediaPlayer2.{n}")),
            );
            Some(names)
        }

        fn playback_status(&self, player: &str) -> Option<String> {
            let (_, status, delay) = self.players.iter().find(|(n, ..)| player.ends_with(n))?;
            std::thread::sleep(*delay);
            status.map(str::to_owned)
        }

        fn send(&self, player: &str, command: &str) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((player.to_owned(), command.to_owned()));
            Ok(())
        }
    }

    #[test]
    fn the_command_reaches_the_playing_player_through_the_bus() {
        let bus = FakeBus::new(&[
            ("chromium.instance1", Some("Stopped"), 0),
            ("firefox.instance_1_2", Some("Playing"), 0),
            ("spotify", None, 0),
        ]);
        let deadline = std::time::Duration::from_secs(5);
        assert_eq!(try_mpris_command(&bus, "PlayPause", deadline), Some(()));
        assert_eq!(
            bus.sent(),
            [(
                "org.mpris.MediaPlayer2.firefox.instance_1_2".to_owned(),
                "PlayPause".to_owned()
            )]
        );

        // Nothing clearly in use: no call, the caller presses the XF86 key.
        let unclear = FakeBus::new(&[("chromium.instance1", None, 0), ("spotify", None, 0)]);
        assert_eq!(try_mpris_command(&unclear, "Next", deadline), None);
        assert!(unclear.sent().is_empty());
    }

    #[test]
    fn a_flush_waits_for_the_media_commands_queued_before_it() {
        // A short-lived caller (inject_action) must not exit before a slow
        // command has reached the player.
        let ran = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&ran);
        let queue = MediaQueue::spawn(move |command| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            log.lock().unwrap().push(command);
        })
        .expect("worker starts");
        assert!(queue.push("PlayPause"));
        assert!(queue.push("Next"));
        assert!(queue.flush(std::time::Duration::from_secs(5)));
        assert_eq!(*ran.lock().unwrap(), ["PlayPause", "Next"]);

        // A command that outlives the timeout is reported, not waited for.
        assert!(queue.push("Previous"));
        assert!(!queue.flush(std::time::Duration::from_millis(10)));
    }

    #[test]
    fn a_slow_idle_player_does_not_delay_the_command() {
        // A hung idle app must not hold the press for its D-Bus timeout.
        let bus = FakeBus::new(&[
            ("chromium.instance1", Some("Stopped"), 3_000),
            ("spotify", Some("Playing"), 0),
        ]);
        let started = std::time::Instant::now();
        assert_eq!(
            try_mpris_command(&bus, "PlayPause", std::time::Duration::from_millis(200)),
            Some(())
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            bus.sent(),
            [(
                "org.mpris.MediaPlayer2.spotify".to_owned(),
                "PlayPause".to_owned()
            )]
        );
    }

    #[test]
    fn a_media_key_goes_to_the_player_in_use_not_the_first_name_on_the_bus() {
        // #2636: an idle Electron app listed first must not swallow the key.
        let bus = players(&[
            ("chromium.instance1", Some("Stopped")),
            ("firefox.instance_1_2", Some("Playing")),
            ("spotify", Some("Paused")),
        ]);
        assert_eq!(
            pick_player(&bus),
            Some("org.mpris.MediaPlayer2.firefox.instance_1_2")
        );

        let one_paused = players(&[
            ("chromium.instance1", Some("Stopped")),
            ("spotify", Some("Paused")),
        ]);
        assert_eq!(
            pick_player(&one_paused),
            Some("org.mpris.MediaPlayer2.spotify")
        );

        // Several paused players: the bus cannot tell which was last used, the desktop can.
        let two_paused = players(&[
            ("chromium.instance1", Some("Stopped")),
            ("firefox.instance_1_2", Some("Paused")),
            ("spotify", Some("Paused")),
        ]);
        assert_eq!(pick_player(&two_paused), None);

        // A lone player is still driven directly, whatever it reports.
        let alone = players(&[("spotify", None)]);
        assert_eq!(pick_player(&alone), Some("org.mpris.MediaPlayer2.spotify"));
        assert_eq!(pick_player(&[]), None);
    }

    #[test]
    fn held_chord_edges_use_inverse_key_order() {
        let modifiers = [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTSHIFT];
        assert_eq!(
            key_phase_events(&modifiers, KeyCode::KEY_P, KeyPhase::Down),
            vec![
                key_ev(KeyCode::KEY_LEFTCTRL, 1),
                key_ev(KeyCode::KEY_LEFTSHIFT, 1),
                key_ev(KeyCode::KEY_P, 1),
                syn(),
            ]
        );
        assert_eq!(
            key_phase_events(&modifiers, KeyCode::KEY_P, KeyPhase::Up),
            vec![
                key_ev(KeyCode::KEY_P, 0),
                key_ev(KeyCode::KEY_LEFTSHIFT, 0),
                key_ev(KeyCode::KEY_LEFTCTRL, 0),
                syn(),
            ]
        );
    }

    /// A one-shot chord leaves out a modifier a held chord keeps down on the
    /// shared device: its release would lift that modifier while the chord is
    /// still held (#2413). Cmd shares Control's key, so a held Cmd chord
    /// keeps the tapped chord's Ctrl out too.
    #[test]
    fn one_shot_chord_leaves_held_chord_modifiers_alone() {
        let mods = [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTSHIFT];
        assert_eq!(unheld_modifiers(&mods, &HeldOutput::default()), mods);

        let mut output = HeldOutput::default();
        let chord: KeyCombo = "Cmd+X".parse().expect("test chord must be valid");
        let chord = HeldChordKind::Chord(chord, HeldKeys::ModifiersOnly);
        let _ = output.transition(None, Some(&chord));
        assert_eq!(
            unheld_modifiers(&mods, &output),
            [KeyCode::KEY_LEFTSHIFT],
            "the held chord's Ctrl must get neither edge"
        );

        let _ = output.transition(Some(&chord), None);
        assert_eq!(
            unheld_modifiers(&mods, &output),
            mods,
            "a released chord no longer keeps its Ctrl out"
        );
    }

    /// libinput reads only the hi-res axes of a device that has them, so a
    /// scroll action without them does nothing.
    #[test]
    fn scroll_actions_send_hi_res_and_legacy_axes_in_one_frame() {
        let (wheel, wheel_hi) = (
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_WHEEL_HI_RES,
        );
        let (hwheel, hwheel_hi) = (
            RelativeAxisCode::REL_HWHEEL,
            RelativeAxisCode::REL_HWHEEL_HI_RES,
        );
        for (dx, dy, hi_res, legacy, sign) in [
            (0, 1, wheel_hi, wheel, 1),
            (0, -1, wheel_hi, wheel, -1),
            (1, 0, hwheel_hi, hwheel, 1),
            (-1, 0, hwheel_hi, hwheel, -1),
        ] {
            assert_eq!(
                scroll_events(&mut ScrollOutput::default(), action_scroll(dx, dy)),
                vec![rel_ev(hi_res, sign * 360), rel_ev(legacy, sign * 3), syn()],
                "scroll ({dx}, {dy})"
            );
        }
    }

    #[test]
    fn modifiers_map_to_linux_without_duplicate_control() {
        let combo = "Cmd+Ctrl+Shift+Alt+A"
            .parse::<KeyCombo>()
            .expect("a valid shortcut must parse");
        assert_eq!(
            modifiers_to_keycodes(&combo),
            vec![
                KeyCode::KEY_LEFTCTRL,
                KeyCode::KEY_LEFTSHIFT,
                KeyCode::KEY_LEFTALT
            ]
        );
    }

    #[test]
    fn hid_usages_map_letters_navigation_and_function_keys() {
        assert_eq!(hid_usage_to_linux(0x04), Some(KeyCode::KEY_A));
        assert_eq!(hid_usage_to_linux(0x50), Some(KeyCode::KEY_LEFT));
        assert_eq!(hid_usage_to_linux(0x3a), Some(KeyCode::KEY_F1));
        assert_eq!(hid_usage_to_linux(0x6f), Some(KeyCode::KEY_F20));
        assert_eq!(hid_usage_to_linux(0x46), Some(KeyCode::KEY_SYSRQ));
        assert_eq!(hid_usage_to_linux(0x49), Some(KeyCode::KEY_INSERT));
        assert_eq!(hid_usage_to_linux(0x56), Some(KeyCode::KEY_KPMINUS));
        assert_eq!(hid_usage_to_linux(0x57), Some(KeyCode::KEY_KPPLUS));
        assert_eq!(hid_usage_to_linux(0x58), Some(KeyCode::KEY_KPENTER));
        assert_eq!(hid_usage_to_linux(0x59), Some(KeyCode::KEY_KP1));
        assert_eq!(hid_usage_to_linux(0x62), Some(KeyCode::KEY_KP0));
        assert_eq!(hid_usage_to_linux(0x67), Some(KeyCode::KEY_KPEQUAL));
        assert_eq!(hid_usage_to_linux(0xff), None);
    }

    /// Every shortcut usage must map to a key the uinput device registered,
    /// or the kernel drops the event and the shortcut silently does nothing.
    #[test]
    fn every_shortcut_usage_maps_to_a_registered_key() {
        for code in 0..=u8::MAX {
            if KeyboardUsage::try_new(code).is_err() {
                continue;
            }
            let key = hid_usage_to_linux(code);
            assert!(key.is_some(), "usage {code:#04x} has no evdev code");
            assert!(
                key.is_some_and(|key| KEY_CAPABILITIES.contains(&key)),
                "usage {code:#04x} maps to {key:?}, which the uinput device does not register"
            );
        }
    }

    /// Pin a handful of representative `Shortcut -> KeyCombo` rows so an
    /// edit to the table can't silently change what Ctrl+C sends.
    /// `BrowserBack` and `Redo` differ from macOS/Windows by design (see
    /// the module doc on `combo`), so each backend pins its own rows.
    #[test]
    fn combo_table_pins_representative_shortcuts() {
        assert_eq!(combo(Shortcut::Copy).rendered_label(), "Ctrl+C");
        assert_eq!(combo(Shortcut::Redo).rendered_label(), "Ctrl+Shift+Z");
        assert_eq!(combo(Shortcut::BrowserBack).rendered_label(), "Alt+Left");
        assert_eq!(combo(Shortcut::NextTab).rendered_label(), "Ctrl+Tab");
        // hid_usage_to_linux must actually resolve every table entry, or a
        // `Shortcut` silently no-ops instead of pressing anything (see
        // `press_combo`'s warn-and-drop path). Iterates `Shortcut::ALL`
        // rather than a hand-copied list, so a newly added `Shortcut`
        // variant is checked here automatically instead of depending on
        // someone remembering to extend a second, independent list.
        for &shortcut in Shortcut::ALL {
            let key = combo(shortcut).key().code();
            assert!(
                hid_usage_to_linux(key).is_some(),
                "{shortcut:?} table entry has no Linux keycode mapping"
            );
        }
    }

    #[test]
    fn hyprland_gate_is_signature_only() {
        assert!(!hyprland_session_from_signature(None));
        assert!(!hyprland_session_from_signature(Some("")));
        assert!(hyprland_session_from_signature(Some(
            "wayland-1_1234567890_1111111111"
        )));
    }

    #[test]
    fn hyprland_launchpad_maps_to_absolute_omarchy_menu_toggle() {
        let (helper, fallback) = hyprland_helper(NativeAction::LaunchpadShow)
            .expect("LaunchpadShow must have a Hyprland helper");
        assert_eq!(helper.program, "omarchy-menu");
        assert_eq!(helper.args, ["toggle"]);
        assert_eq!(HELPER_PREFIXES, ["/usr/bin", "/usr/local/bin"]);
        assert_eq!(fallback.modifiers, [KeyCode::KEY_LEFTMETA]);
        assert_eq!(fallback.key, KeyCode::KEY_SPACE);
    }

    #[test]
    fn hyprland_desktops_map_to_hyprctl_workspace() {
        let (next, next_fallback) = hyprland_helper(NativeAction::NextDesktop)
            .expect("NextDesktop must have a Hyprland helper");
        assert_eq!(next.program, "hyprctl");
        assert_eq!(next.args, ["dispatch", "workspace", "e+1"]);
        assert_eq!(
            next.retry_args,
            Some(&["dispatch", r#"hl.dsp.focus({ workspace = "e+1" })"#][..])
        );
        assert_eq!(next_fallback.modifiers, [KeyCode::KEY_LEFTMETA]);
        assert_eq!(next_fallback.key, KeyCode::KEY_TAB);

        let (prev, prev_fallback) = hyprland_helper(NativeAction::PreviousDesktop)
            .expect("PreviousDesktop must have a Hyprland helper");
        assert_eq!(prev.program, "hyprctl");
        assert_eq!(prev.args, ["dispatch", "workspace", "e-1"]);
        assert_eq!(
            prev.retry_args,
            Some(&["dispatch", r#"hl.dsp.focus({ workspace = "e-1" })"#][..])
        );
        assert_eq!(
            prev_fallback.modifiers,
            [KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTSHIFT]
        );
        assert_eq!(prev_fallback.key, KeyCode::KEY_TAB);
    }

    #[test]
    fn a_failed_helper_run_is_retried_once_with_its_retry_args() {
        let sh = Path::new("/bin/sh");
        let spawn = |code: &str| {
            Command::new(sh)
                .args(["-c", &format!("exit {code}")])
                .spawn()
                .expect("spawn /bin/sh")
        };
        assert!(wait_with_retry(spawn("0"), sh, None));
        // A successful first run must not run the retry: here it would hang
        // until the helper timeout, so returning at once proves it was skipped.
        let started = std::time::Instant::now();
        assert!(wait_with_retry(spawn("0"), sh, Some(&["-c", "sleep 10"])));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(!wait_with_retry(spawn("7"), sh, None));
        assert!(wait_with_retry(spawn("7"), sh, Some(&["-c", "exit 0"])));
        assert!(!wait_with_retry(spawn("7"), sh, Some(&["-c", "exit 7"])));
    }

    #[test]
    fn hyprland_mac_only_natives_stay_skipped() {
        assert_eq!(hyprland_helper(NativeAction::MissionControl), None);
        assert_eq!(hyprland_helper(NativeAction::AppExpose), None);
        assert_eq!(hyprland_helper(NativeAction::ShowDesktop), None);
        assert_eq!(hyprland_helper(NativeAction::LockScreen), None);
        assert_eq!(hyprland_helper(NativeAction::Screenshot), None);
    }

    #[test]
    fn hyprland_lock_uses_omarchy_helper_not_logind() {
        let helper = hyprland_lock_helper();
        assert_eq!(helper.program, "omarchy-system-lock");
        assert_eq!(helper.args, [] as [&str; 0]);
        assert_eq!(HELPER_PREFIXES, ["/usr/bin", "/usr/local/bin"]);
    }

    #[test]
    fn hyprland_lock_fallback_is_never_super_l() {
        let hyprland = hyprland_lock_fallback_chord();
        assert_eq!(
            hyprland.modifiers,
            [KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTCTRL]
        );
        assert_eq!(hyprland.key, KeyCode::KEY_L);

        let generic = generic_linux_lock_fallback_chord();
        assert_eq!(generic.modifiers, [KeyCode::KEY_LEFTMETA]);
        assert_eq!(generic.key, KeyCode::KEY_L);
        assert_ne!(hyprland.modifiers, generic.modifiers);
    }

    #[test]
    fn allowlisted_helpers_are_absolute_and_reject_path_escape() {
        let dir =
            std::env::temp_dir().join(format!("openlogi-inject-allowlist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp allowlist dir");
        let helper = dir.join("omarchy-menu");
        std::fs::write(&helper, []).expect("placeholder helper file");

        let prefix = dir.to_str().expect("utf-8 temp path");
        let resolved = resolve_allowlisted_under("omarchy-menu", &[prefix]);
        assert_eq!(resolved.as_deref(), Some(helper.as_path()));
        assert!(resolved.expect("resolved helper").is_absolute());
        assert_eq!(
            resolve_allowlisted_under("../omarchy-menu", &[prefix]),
            None
        );
        assert_eq!(
            resolve_allowlisted_under("omarchy-menu/../../bin/sh", &[prefix]),
            None
        );
        assert_eq!(
            resolve_allowlisted_under("omarchy-menu", &["/no/such/openlogi-prefix"]),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gnome_detection_matches_on_current_desktop_case_insensitively() {
        for (value, expected) in [
            ("GNOME", true),
            ("ubuntu:GNOME", true),
            ("gnome-classic", true),
            ("KDE", false),
            ("", false),
        ] {
            assert_eq!(
                super::desktop_is_gnome(value),
                expected,
                "XDG_CURRENT_DESKTOP={value:?}"
            );
        }
    }

    #[test]
    fn capture_region_mods_picks_the_desktops_chord() {
        assert_eq!(capture_region_mods(None), vec![]);
        assert_eq!(capture_region_mods(Some("gnome")), vec![]);
        assert_eq!(capture_region_mods(Some("unity")), vec![]);
        assert_eq!(
            capture_region_mods(Some("x-cinnamon")),
            vec![KeyCode::KEY_LEFTSHIFT]
        );
        assert_eq!(
            capture_region_mods(Some("mate")),
            vec![KeyCode::KEY_LEFTSHIFT]
        );
        assert_eq!(
            capture_region_mods(Some("xfce")),
            vec![KeyCode::KEY_LEFTSHIFT]
        );
        assert_eq!(
            capture_region_mods(Some("kde")),
            vec![KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTSHIFT]
        );
        // GNOME-on-Ubuntu reports "ubuntu:gnome" — the compound string must
        // still resolve to the GNOME (no-op) branch, not fall through.
        assert_eq!(capture_region_mods(Some("ubuntu:gnome")), vec![]);
    }

    #[test]
    fn desktop_switch_mods_picks_the_desktops_chord() {
        let ctrl_alt: &[KeyCode] = &[KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTALT];
        let super_ctrl: &[KeyCode] = &[KeyCode::KEY_LEFTMETA, KeyCode::KEY_LEFTCTRL];
        for (desktop, expected) in [
            (None, ctrl_alt),
            (Some("gnome"), ctrl_alt),
            (Some("ubuntu:gnome"), ctrl_alt),
            (Some("cosmic"), super_ctrl),
            // Any entry of the colon-separated list selects COSMIC's chord...
            (Some("pop:cosmic"), super_ctrl),
            // ...but only a whole entry, not a substring of another name.
            (Some("cosmic-like"), ctrl_alt),
            // KWin binds Ctrl+Meta+←/→, not GNOME's Ctrl+Alt (#2487). This is
            // the chord KDE presses when the KWin D-Bus call is not handled.
            (Some("kde"), super_ctrl),
            (Some("kde-like"), ctrl_alt),
        ] {
            assert_eq!(
                desktop_switch_mods(desktop),
                expected,
                "XDG_CURRENT_DESKTOP={desktop:?}"
            );
        }
    }
}
