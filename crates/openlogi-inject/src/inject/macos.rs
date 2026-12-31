//! Platform helpers for synthesising OS-level input events on macOS.

use core_graphics::event::{CGEventFlags, CGEventType};

use openlogi_core::binding::{
    Action, Effect, KeyCombo, MediaKey, MouseButton, NativeAction, Shortcut,
};

#[expect(
    unsafe_code,
    reason = "private ApplicationServices SPI symbols are resolved via dlopen/dlsym FFI"
)]
mod app_services;
#[expect(
    unsafe_code,
    reason = "AX attribute copies use an out-pointer and AXChildren's element type is unchecked"
)]
mod ax;
mod browser;
/// These actions are driven by the Dock, and synthesising their keyboard
/// shortcut is unreliable — the WindowServer matcher needs the exact configured
/// key (incl. the Fn flag) and Show Desktop's in particular doesn't respond. So
/// we post the action straight to the Dock via the private
/// `CoreDockSendNotification` SPI, which fires it regardless of the user's
/// Keyboard settings.
///
/// Isolated in its own submodule so the `unsafe` the `dlopen`/`dlsym` FFI
/// needs is scoped here rather than spread across the platform helpers.
#[expect(
    unsafe_code,
    reason = "the private CoreDockSendNotification SPI is only reachable via dlopen/dlsym FFI"
)]
mod dock;
mod drag;
mod event;
mod keyboard;
#[expect(
    unsafe_code,
    reason = "Text Input Source Services and UCKeyTranslate have no objc2 bindings"
)]
mod keyboard_layout;
mod keycode;
mod main_thread;
#[expect(
    unsafe_code,
    reason = "Accessibility element creation and actions are unsafe FFI calls"
)]
mod menu_shortcut;
mod microphone;
mod scroll;
#[expect(
    unsafe_code,
    reason = "read-only SkyLight SPI and AppKit notification registration require FFI"
)]
mod spaces;
/// Going through the system records respects the user's configured shortcut
/// instead of assuming one, and is independent of the keyboard layout because
/// each record names a physical key. Screenshots temporarily enable a hotkey
/// the user has disabled; Space switches only read theirs.
#[expect(
    unsafe_code,
    reason = "CGS symbolic hotkey SPI is only reachable via dlopen/dlsym FFI"
)]
mod symbolic_hotkey;
#[cfg(test)]
mod tests;
mod virtual_keyboard;

use app_services::symbol as app_services_symbol;
pub(super) use browser::ax_browser_navigate;
use dock::{app_expose, launchpad, mission_control, show_desktop};
pub(super) use drag::{Drag, Glide};
use event::SyntheticEvent;
use keyboard::post_key;
pub(super) use keyboard::{hold_keys, press_combo, type_text};
use keyboard_layout::layout_key;
pub(super) use keycode::pressed_usage;
use menu_shortcut::{MenuPress, MenuShortcut};
pub(crate) use microphone::{
    changed_notification as microphone_changed, muted as microphone_muted,
};
use scroll::dispatch_scroll;
pub use scroll::zoom_gesture_engaged_by;
pub(super) use scroll::{post_phased_scroll, post_scroll, post_smooth_scroll};
pub(super) use spaces::{natural_scrolling, set_desktop_switch};
use spaces::{next_desktop, previous_desktop};
use symbolic_hotkey::{capture_region, screenshot};
pub use virtual_keyboard::{VirtualKeyboard, is_virtual_keyboard_product};

// NX_KEYTYPE_* constants from <IOKit/hidsystem/ev_keymap.h>.
const NX_KEYTYPE_SOUND_UP: i32 = 0;
const NX_KEYTYPE_SOUND_DOWN: i32 = 1;
const NX_KEYTYPE_MUTE: i32 = 7;
const NX_KEYTYPE_PLAY: i32 = 16;
const NX_KEYTYPE_NEXT: i32 = 17;
const NX_KEYTYPE_PREVIOUS: i32 = 18;

pub(super) fn execute(action: &Action) {
    match action.effect() {
        // Suppressed input: captured but deliberately produces no event.
        Effect::None => {}
        // Remapping a *different* button to a click lands here (e.g. Back →
        // MiddleClick). A button left on its own native click never reaches
        // this — the hook passes it straight through to the OS.
        Effect::Click(button) => dispatch_click(button),
        Effect::Shortcut(shortcut) if MENU_SHORTCUTS.contains(&shortcut) => {
            press_menu_shortcut(&combo(shortcut));
        }
        Effect::Shortcut(shortcut) => press_combo(&combo(shortcut)),
        Effect::Key(combo) | Effect::HeldKey(combo) => press_combo(combo),
        Effect::Scroll { dx, dy } => dispatch_scroll(dx, dy),
        // Media/volume controls are NX system-defined keys, not ordinary
        // keyboard virtual-key events. Posting kVK_Volume* through
        // CGEventCreateKeyboardEvent is ignored by macOS' volume handler.
        Effect::Media(MediaKey::MicrophoneMute) => microphone::toggle(),
        Effect::Media(key) => post_media_key(nx_key(key)),
        Effect::Native(native) => dispatch_native(native),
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

fn dispatch_click(button: MouseButton) {
    use CGEventType::{
        LeftMouseDown, LeftMouseUp, OtherMouseDown, OtherMouseUp, RightMouseDown, RightMouseUp,
    };
    let (edges, number) = match button {
        MouseButton::Left => ([LeftMouseDown, LeftMouseUp], 0),
        MouseButton::Right => ([RightMouseDown, RightMouseUp], 1),
        MouseButton::Middle => ([OtherMouseDown, OtherMouseUp], 2),
        MouseButton::Back => ([OtherMouseDown, OtherMouseUp], 3),
        MouseButton::Forward => ([OtherMouseDown, OtherMouseUp], 4),
        MouseButton::Button6 => ([OtherMouseDown, OtherMouseUp], 5),
        MouseButton::Button7 => ([OtherMouseDown, OtherMouseUp], 6),
        MouseButton::Button8 => ([OtherMouseDown, OtherMouseUp], 7),
        MouseButton::Button9 => ([OtherMouseDown, OtherMouseUp], 8),
    };
    for edge in SyntheticEvent::click(edges, number).into_iter().flatten() {
        edge.post();
    }
}

/// Pressed as the frontmost app's menu item, so AppKit's remapping of a
/// shortcut the layout cannot reach finds them (see [`menu_shortcut`]).
const MENU_SHORTCUTS: [Shortcut; 2] = [Shortcut::BrowserBack, Shortcut::BrowserForward];

/// Must run before the run loop starts.
pub(super) fn prepare_menu_shortcuts(mtm: objc2::MainThreadMarker) {
    menu_shortcut::prepare(mtm, MENU_SHORTCUTS.map(combo));
}

fn press_menu_shortcut(combo: &KeyCombo) {
    let localized = menu_shortcut::localized(combo);
    match menu_shortcut::press_menu_item(combo, localized.as_ref()) {
        MenuPress::Pressed => {
            tracing::debug!(
                ?localized,
                "shortcut pressed as the frontmost app's menu item"
            );
            return;
        }
        MenuPress::TargetChanged => {
            tracing::debug!(
                ?localized,
                "frontmost app changed during the menu search — shortcut dropped"
            );
            return;
        }
        MenuPress::NotPressed => {}
    }
    let Some(shortcut) =
        localized.filter(|shortcut| MenuShortcut::written(combo).as_ref() != Some(shortcut))
    else {
        // Outside the agent, or a layout that keeps the shortcut as written.
        press_combo(combo);
        return;
    };
    // The layout remaps the shortcut, so its written keys are another
    // shortcut here: press the remapped one, or nothing.
    let mut chars = shortcut.key.chars();
    let Some(vk) = chars
        .next()
        .filter(|_| chars.next().is_none())
        .and_then(|key| layout_key(key, shortcut.modifiers.command))
    else {
        tracing::debug!(
            ?shortcut,
            "no key types the remapped shortcut — nothing pressed"
        );
        return;
    };
    tracing::debug!(
        ?shortcut,
        "no menu item shows the shortcut — pressing its remapped keys"
    );
    post_key(vk, modifier_flags(shortcut.modifiers));
}

fn modifier_flags(modifiers: menu_shortcut::Modifiers) -> CGEventFlags {
    let mut flags = CGEventFlags::CGEventFlagNull;
    for (held, flag) in [
        (modifiers.command, CGEventFlags::CGEventFlagCommand),
        (modifiers.shift, CGEventFlags::CGEventFlagShift),
        (modifiers.option, CGEventFlags::CGEventFlagAlternate),
        (modifiers.control, CGEventFlags::CGEventFlagControl),
    ] {
        if held {
            flags |= flag;
        }
    }
    flags
}

/// Parsed through [`KeyCombo`]'s existing, tested `FromStr` rather than
/// hand-built modifier bits — the table stays a flat, auditable list of
/// chord strings instead of a second bit-packing call site.
fn combo(shortcut: Shortcut) -> KeyCombo {
    let text = match shortcut {
        Shortcut::Copy => "Cmd+C",
        Shortcut::Paste => "Cmd+V",
        Shortcut::Cut => "Cmd+X",
        Shortcut::Undo => "Cmd+Z",
        Shortcut::Redo => "Cmd+Shift+Z",
        Shortcut::SelectAll => "Cmd+A",
        Shortcut::Find => "Cmd+F",
        Shortcut::Save => "Cmd+S",
        // The agent bypasses this shortcut table for captured Safari targets,
        // using ax_navigate_browser instead. Direct execution uses shortcuts.
        Shortcut::BrowserBack => "Cmd+[",
        Shortcut::BrowserForward => "Cmd+]",
        Shortcut::NewTab => "Cmd+T",
        Shortcut::CloseTab => "Cmd+W",
        Shortcut::ReopenTab => "Cmd+Shift+T",
        Shortcut::NextTab => "Ctrl+Tab",
        Shortcut::PrevTab => "Ctrl+Shift+Tab",
        Shortcut::ReloadPage => "Cmd+R",
    };
    super::parse_shortcut(text)
}

/// The menu item matches the character Q, so the chord goes through the layout
/// like any shortcut.
const LOCK_SCREEN_CHORD: &str = "Cmd+Ctrl+Q";

/// The Edit menu's Emoji & Symbols chord, which opens the Character Viewer.
const EMOJI_PICKER_CHORD: &str = "Cmd+Ctrl+Space";

/// Lock Screen is an Apple menu item, reachable only by its chord.
fn dispatch_native(native: NativeAction) {
    match native {
        NativeAction::MissionControl => mission_control(),
        NativeAction::AppExpose => app_expose(),
        NativeAction::PreviousDesktop => previous_desktop(),
        NativeAction::NextDesktop => next_desktop(),
        NativeAction::ShowDesktop => show_desktop(),
        NativeAction::LaunchpadShow => launchpad(),
        NativeAction::LockScreen => press_combo(&super::parse_shortcut(LOCK_SCREEN_CHORD)),
        NativeAction::Screenshot => screenshot(),
        NativeAction::CaptureRegion => capture_region(),
        // Sleep has no CGEvent equivalent (the WindowServer ignores a
        // synthesised power key), so ask powermanagement directly. `pmset
        // sleepnow` works for the console user without privileges.
        NativeAction::Sleep => sleep_system(),
        NativeAction::EmojiPicker => press_combo(&super::parse_shortcut(EMOJI_PICKER_CHORD)),
        NativeAction::QuickSettings => {
            tracing::debug!("Control Center has no shortcut — action skipped");
        }
    }
}

fn nx_key(key: MediaKey) -> i32 {
    match key {
        MediaKey::PlayPause => NX_KEYTYPE_PLAY,
        MediaKey::NextTrack => NX_KEYTYPE_NEXT,
        MediaKey::PrevTrack => NX_KEYTYPE_PREVIOUS,
        MediaKey::VolumeUp => NX_KEYTYPE_SOUND_UP,
        MediaKey::VolumeDown => NX_KEYTYPE_SOUND_DOWN,
        MediaKey::Mute => NX_KEYTYPE_MUTE,
        MediaKey::MicrophoneMute => unreachable!("microphone mute uses Core Audio"),
    }
}

pub(super) fn run_apple_script(src: &str) {
    let mut command = std::process::Command::new("/usr/bin/osascript");
    command.args(["-e", src]);
    super::run_to_end(command, "AppleScript");
}

pub(super) fn run_shell_command(cmd: &str) {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", cmd]);
    super::run_to_end(command, "shell command");
}

/// Runs on the hook/gesture dispatch threads, which have no run loop to
/// drain autorelease pools, and both `NSEvent` creation and the `CGEvent`
/// getter autorelease temporaries — so the exchange sits inside an
/// explicit `autoreleasepool`, same as the hook's `frontmost_application`.
fn post_media_key(nx_key: i32) {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    use objc2_core_graphics::{CGEvent, CGEventTapLocation};
    use objc2_foundation::NSPoint;

    const NX_SUBTYPE_AUX_CONTROL_BUTTONS: i16 = 8;
    const NX_KEY_DOWN: i32 = 0x0A;
    const NX_KEY_UP: i32 = 0x0B;

    autoreleasepool(|_| {
        // Carry the modifiers the user is holding, as the real key would: apps
        // like Volume Control and macOS's own Option+Shift fine-step volume
        // read them off the media key event.
        let modifiers =
            NSEvent::modifierFlags_class() & NSEventModifierFlags::DeviceIndependentFlagsMask;
        for (state, phase) in [(NX_KEY_DOWN, "down"), (NX_KEY_UP, "up")] {
            // data1 layout for subtype 8: high word is NX_KEYTYPE_*, next byte
            // is key state (0x0A down, 0x0B up), low bit is repeat (0 here).
            let data1 = ((nx_key << 16) | (state << 8)) as isize;
            let Some(ns_event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::SystemDefined,
                NSPoint::new(0.0, 0.0),
                modifiers,
                0.0,
                0,
                None,
                NX_SUBTYPE_AUX_CONTROL_BUTTONS,
                data1,
                0,
            ) else {
                tracing::warn!(nx_key, phase, "NSEvent::otherEventWithType failed");
                return;
            };
            let Some(cg_event) = ns_event.CGEvent() else {
                tracing::warn!(nx_key, phase, "NSEvent::CGEvent failed");
                return;
            };
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&cg_event));
        }
    });
}

/// The child is reaped on a detached thread so it can't linger as a zombie in
/// this long-running agent.
fn sleep_system() {
    match std::process::Command::new("/usr/bin/pmset")
        .arg("sleepnow")
        .spawn()
    {
        Ok(mut child) => {
            tracing::debug!("Sleep via pmset sleepnow");
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!(error = %e, "pmset sleepnow spawn failed"),
    }
}
