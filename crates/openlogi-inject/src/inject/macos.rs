//! Platform helpers for synthesising OS-level input events on macOS.

use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use openlogi_core::binding::{
    Action, ClickButton, Effect, KeyCombo, KeyboardUsage, MediaKey, MouseButton, NativeAction,
    Shortcut,
};

use super::{HeldKey, HeldModifiers, KeyPhase};

/// Shared resolver for private ApplicationServices and SkyLight SPI.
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
/// WindowServer window/space actions (Mission Control, App Exposé, Show
/// Desktop, Launchpad).
///
/// These are driven by the Dock, and synthesising their keyboard shortcut is
/// unreliable — the WindowServer matcher needs the exact configured key
/// (incl. the Fn flag) and Show Desktop's in particular doesn't respond. So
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
mod scroll;
/// Space switches — DockSwipe events, instant or a timed slide, or the user's
/// Space shortcut for a slide — with read-only, per-display Space
/// confirmation.
#[expect(
    unsafe_code,
    reason = "read-only SkyLight SPI and AppKit notification registration require FFI"
)]
mod spaces;
/// Screenshots and Space switches, posted through their system symbolic
/// hotkey records.
///
/// That respects the user's configured shortcut instead of assuming one, and
/// is independent of the keyboard layout because each record names a
/// physical key. Screenshots temporarily enable a hotkey the user has
/// disabled; Space switches only read theirs.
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
use keyboard_layout::layout_key;
use keycode::hid_usage_to_macos;
pub(super) use keycode::pressed_usage;
use menu_shortcut::{MenuPress, MenuShortcut};
use scroll::dispatch_scroll;
pub use scroll::zoom_gesture_engaged;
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

/// macOS implementation: classify `action` into an [`Effect`] and dispatch
/// to the appropriate event helper.
pub(super) fn execute(action: &Action) {
    match action.effect() {
        // Suppressed input: captured but deliberately produces no event.
        Effect::None => {}
        // Remapping a *different* button to a click lands here (e.g. Back →
        // MiddleClick). A button left on its own native click never reaches
        // this — the hook passes it straight through to the OS.
        Effect::Click(button) => dispatch_click(button),
        Effect::AdvancedClick(click) => super::advanced_click(click),
        Effect::Shortcut(shortcut) if MENU_SHORTCUTS.contains(&shortcut) => {
            press_menu_shortcut(&combo(shortcut));
        }
        Effect::Shortcut(shortcut) => press_combo(&combo(shortcut)),
        Effect::Key(combo) | Effect::HeldKey(combo) => press_combo(combo),
        Effect::Scroll { dx, dy } => dispatch_scroll(dx, dy),
        // Media/volume controls are NX system-defined keys, not ordinary
        // keyboard virtual-key events. Posting kVK_Volume* through
        // CGEventCreateKeyboardEvent is ignored by macOS' volume handler.
        Effect::Media(key) => post_media_key(nx_key(key)),
        Effect::Native(native) => dispatch_native(native),
        Effect::Script(script) => super::dispatch_script(script),
        // TypeText emits a unicode string, layout-independent.
        Effect::Text(text) => type_text(text),
        Effect::AgentSide => {
            tracing::debug!(
                action = action.label(),
                "device action handled by hook/HID layer"
            );
        }
    }
}

/// Synthesise a click for `button` at the cursor location. Extra buttons
/// post the real button4/5 the OS treats as back/forward.
fn dispatch_click(button: MouseButton) {
    match button {
        MouseButton::Left => post_click(CGMouseButton::Left),
        MouseButton::Right => post_click(CGMouseButton::Right),
        MouseButton::Middle => post_click(CGMouseButton::Center),
        // Button numbers are 0-indexed (3 = back / "button 4", 4 = forward /
        // "button 5").
        MouseButton::Back => post_other_button(3),
        MouseButton::Forward => post_other_button(4),
    }
}

/// Shortcuts pressed as the frontmost app's menu item, so AppKit's remapping
/// of a shortcut the layout cannot reach finds them (see [`menu_shortcut`]).
const MENU_SHORTCUTS: [Shortcut; 2] = [Shortcut::BrowserBack, Shortcut::BrowserForward];

/// Install the probes [`menu_shortcut`] reads. Must run on the main thread
/// before the run loop starts.
pub(super) fn prepare_menu_shortcuts(mtm: objc2::MainThreadMarker) {
    menu_shortcut::prepare(mtm, MENU_SHORTCUTS.map(combo));
}

/// Press `combo` as the frontmost app's menu item. Without one, press the
/// keys the menus show it as under the current layout, as the user would.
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

/// The macOS chord for each named [`Shortcut`].
///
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

/// The Apple menu's Lock Screen chord. The menu item matches the character Q,
/// so the chord goes through the layout like any shortcut.
const LOCK_SCREEN_CHORD: &str = "Cmd+Ctrl+Q";

/// Dispatch a window-manager or power [`NativeAction`].
///
/// Window-manager actions and screenshots go straight to the Dock or
/// WindowServer through private SPIs rather than a synthesised keyboard chord
/// — see the module docs on [`mission_control`] and friends for why. Lock
/// Screen is an Apple menu item, reachable only by its chord.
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
    }
}

/// Post a mouse-down + mouse-up pair for `button` at the cursor's current
/// location.
///
/// Posted at the HID tap location, so OpenLogi's own event tap sees the
/// synthetic click too: a `LeftClick`/`RightClick` flows straight through
/// (the tap never owns the primary buttons), and a `MiddleClick` is left
/// alone unless the user has *also* remapped the middle button.
fn post_click(button: CGMouseButton) {
    post_click_burst(button, 1, &[], HeldModifiers::default());
}

/// Post `count` clicks of `button` at the cursor location with `keys` pressed
/// around them, starting from the `held` synthetic modifiers and ending there.
pub(super) fn advanced_click(
    button: ClickButton,
    count: u8,
    keys: &[HeldKey],
    held: HeldModifiers,
) {
    let button = match button {
        ClickButton::Left => CGMouseButton::Left,
        ClickButton::Right => CGMouseButton::Right,
        ClickButton::Middle => CGMouseButton::Center,
    };
    post_click_burst(button, count, keys, held);
}

/// Build every event of the burst, then post them. A burst with an event that
/// cannot be built posts nothing, so it leaves no button or modifier down.
fn post_click_burst(button: CGMouseButton, count: u8, keys: &[HeldKey], held: HeldModifiers) {
    let events =
        LiveBurst::new(button).and_then(|mut build| burst_events(count, keys, held, &mut build));
    let Some(events) = events else {
        tracing::warn!("a click event could not be built — nothing posted");
        return;
    };
    for event in events {
        event.post();
    }
}

/// Builds the events of a click burst without posting them.
trait BuildBurst {
    type Event;
    /// One edge of the modifier key `vk`.
    fn key(&mut self, vk: u16, flags: CGEventFlags, phase: KeyPhase) -> Option<Self::Event>;
    /// One edge of the `click_state`th click, with `flags` added to the flags
    /// the event already carries.
    fn mouse(
        &mut self,
        phase: KeyPhase,
        click_state: i64,
        flags: CGEventFlags,
    ) -> Option<Self::Event>;
}

/// The modifier downs, `count` down + up pairs, and the modifier ups in
/// reverse, or `None` when any of them cannot be built.
///
/// AppKit takes an event's click count from its click state, not from the
/// time between clicks, so the `n`th pair carries click state `n`. A real
/// single click carries click state 1 as well.
fn burst_events<B: BuildBurst>(
    count: u8,
    keys: &[HeldKey],
    held: HeldModifiers,
    build: &mut B,
) -> Option<Vec<B::Event>> {
    let mut modifiers = held;
    let mut events = Vec::with_capacity(2 * (keys.len() + usize::from(count)));
    for &key in keys {
        let (vk, flags) = held_key_event(key, KeyPhase::Down, &mut modifiers)?;
        events.push(build.key(vk, flags, KeyPhase::Down)?);
    }
    let flags = held_modifier_flags(modifiers);
    for click_state in 1..=i64::from(count) {
        for phase in [KeyPhase::Down, KeyPhase::Up] {
            events.push(build.mouse(phase, click_state, flags)?);
        }
    }
    for &key in keys.iter().rev() {
        let (vk, flags) = held_key_event(key, KeyPhase::Up, &mut modifiers)?;
        events.push(build.key(vk, flags, KeyPhase::Up)?);
    }
    debug_assert_eq!(modifiers, held);
    Some(events)
}

/// One built event of a click burst.
enum BurstEvent {
    /// A modifier edge. The virtual HID keyboard carries it when it can, and
    /// `event` is the fallback.
    Key {
        vk: u16,
        phase: KeyPhase,
        event: CGEvent,
    },
    Mouse(CGEvent),
}

impl BurstEvent {
    fn post(self) {
        match self {
            Self::Key { vk, phase, event } => {
                if !virtual_keyboard::edge(vk, phase) {
                    post_synthetic_keyboard_cg_event(&event);
                }
            }
            Self::Mouse(event) => event.post(CGEventTapLocation::HID),
        }
    }
}

/// Builds the `CGEvent`s of a burst of `button` at the cursor location.
struct LiveBurst {
    src: CGEventSource,
    location: CGPoint,
    button: CGMouseButton,
}

impl LiveBurst {
    fn new(button: CGMouseButton) -> Option<Self> {
        let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
        // A fresh event reports the current pointer location; mouse events need
        // an explicit position or they land at (0, 0).
        let location =
            CGEvent::new(src.clone()).map_or_else(|()| CGPoint::new(0., 0.), |e| e.location());
        Some(Self {
            src,
            location,
            button,
        })
    }
}

impl BuildBurst for LiveBurst {
    type Event = BurstEvent;

    fn key(&mut self, vk: u16, flags: CGEventFlags, phase: KeyPhase) -> Option<BurstEvent> {
        key_event(vk, flags, phase).map(|event| BurstEvent::Key { vk, phase, event })
    }

    fn mouse(
        &mut self,
        phase: KeyPhase,
        click_state: i64,
        flags: CGEventFlags,
    ) -> Option<BurstEvent> {
        let (down, up) = match self.button {
            CGMouseButton::Left => (CGEventType::LeftMouseDown, CGEventType::LeftMouseUp),
            CGMouseButton::Right => (CGEventType::RightMouseDown, CGEventType::RightMouseUp),
            CGMouseButton::Center => (CGEventType::OtherMouseDown, CGEventType::OtherMouseUp),
        };
        let kind = match phase {
            KeyPhase::Down => down,
            KeyPhase::Up => up,
        };
        let event =
            CGEvent::new_mouse_event(self.src.clone(), kind, self.location, self.button).ok()?;
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click_state);
        if !flags.is_empty() {
            event.set_flags(event.get_flags() | flags);
        }
        tag_synthetic(&event);
        Some(BurstEvent::Mouse(event))
    }
}

/// Post a down + up pair for an "extra" mouse button by its raw button
/// number (3 = back / "button 4", 4 = forward / "button 5"). These are the
/// native events browsers and most apps interpret as back/forward.
///
/// `CGMouseButton` only names Left/Right/Center, so we create an
/// `OtherMouse` event and override `MOUSE_EVENT_BUTTON_NUMBER` to address
/// buttons ≥ 3. Tagged via [`tag_synthetic`] so OpenLogi's own event tap
/// ignores it instead of re-translating it into a Back/Forward press.
fn post_other_button(button_number: i64) {
    let Ok(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        tracing::warn!("CGEventSource::new failed for extra mouse button");
        return;
    };
    let location =
        CGEvent::new(src.clone()).map_or_else(|()| CGPoint::new(0., 0.), |e| e.location());
    for (kind, phase) in [
        (CGEventType::OtherMouseDown, "down"),
        (CGEventType::OtherMouseUp, "up"),
    ] {
        if let Ok(ev) = CGEvent::new_mouse_event(src.clone(), kind, location, CGMouseButton::Center)
        {
            ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, button_number);
            tag_synthetic(&ev);
            ev.post(CGEventTapLocation::HID);
        } else {
            tracing::warn!(phase, "CGEvent::new_mouse_event failed for extra button");
        }
    }
}

/// Stamp [`SYNTHETIC_EVENT_USER_DATA`](super::SYNTHETIC_EVENT_USER_DATA)
/// into the event's source user-data so OpenLogi's own event tap recognises
/// and skips its own injections instead of treating them as fresh input
/// (e.g. re-translating a synthesized button 4/5 into a Back/Forward press,
/// misreading a remapped click as a new gesture hold, or firing a remapped
/// key's binding from a shortcut that presses it).
fn tag_synthetic(ev: &CGEvent) {
    ev.set_integer_value_field(
        EventField::EVENT_SOURCE_USER_DATA,
        super::SYNTHETIC_EVENT_USER_DATA,
    );
}

/// Post one keyboard edge for `vk`: through the virtual HID keyboard when it
/// carries the edge, otherwise as a `CGEvent` with `flags` set. The virtual
/// keyboard ignores `flags`, because it already holds the modifier keys
/// whose edges preceded this one.
fn post_key_phase(vk: u16, flags: CGEventFlags, phase: KeyPhase) {
    if !virtual_keyboard::edge(vk, phase) {
        post_cg_key_phase(vk, flags, phase);
    }
}

/// Post one keyboard edge for `vk` with `flags` set as a `CGEvent`.
fn post_cg_key_phase(vk: u16, flags: CGEventFlags, phase: KeyPhase) {
    if let Some(event) = key_event(vk, flags, phase) {
        post_synthetic_keyboard_cg_event(&event);
    }
}

/// Post a synthesized keyboard `CGEvent` at the HID tap location. In tests
/// the event is recorded instead of posted, so routing tests can tell CGEvents
/// from virtual-HID output apart.
pub(super) fn post_synthetic_keyboard_cg_event(event: &CGEvent) {
    #[cfg(test)]
    record_posted_cg_event(event);
    #[cfg(not(test))]
    event.post(CGEventTapLocation::HID);
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PostedCgEvent {
    pub(super) keycode: i64,
    pub(super) down: bool,
    pub(super) flags: CGEventFlags,
}

#[cfg(test)]
std::thread_local! {
    static POSTED_CG_EVENTS: std::cell::RefCell<Vec<PostedCgEvent>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(super) fn clear_posted_cg_events() {
    POSTED_CG_EVENTS.with(|events| events.borrow_mut().clear());
}

#[cfg(test)]
pub(super) fn take_posted_cg_events() -> Vec<PostedCgEvent> {
    POSTED_CG_EVENTS.with(|events| std::mem::take(&mut *events.borrow_mut()))
}

#[cfg(test)]
fn record_posted_cg_event(event: &CGEvent) {
    let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    let down = match event.get_type() {
        CGEventType::KeyDown => true,
        CGEventType::FlagsChanged => event.get_flags().contains(match keycode {
            0x37 => CGEventFlags::CGEventFlagCommand,
            0x38 => CGEventFlags::CGEventFlagShift,
            0x3a => CGEventFlags::CGEventFlagAlternate,
            0x3b => CGEventFlags::CGEventFlagControl,
            _ => CGEventFlags::empty(),
        }),
        _ => false,
    };
    POSTED_CG_EVENTS.with(|events| {
        events.borrow_mut().push(PostedCgEvent {
            keycode,
            down,
            flags: event.get_flags(),
        });
    });
}

/// One keyboard edge for `vk` with `flags` set, tagged as OpenLogi's own so
/// the hook lets it through.
fn key_event(vk: u16, mut flags: CGEventFlags, phase: KeyPhase) -> Option<CGEvent> {
    let Ok(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        tracing::warn!("CGEventSource::new failed");
        return None;
    };
    let down = phase == KeyPhase::Down;
    let Ok(event) = CGEvent::new_keyboard_event(src, vk, down) else {
        tracing::warn!(?phase, "CGEvent::new_keyboard_event failed");
        return None;
    };
    // Include keypad identity in the explicit flag mask for taps, held
    // edges, and virtual-HID failure recovery alike.
    if matches!(keycode::macos_to_hid_usage(vk), Some(0x54..=0x63 | 0x67)) {
        flags |= CGEventFlags::CGEventFlagNumericPad;
    }
    event.set_flags(flags);
    tag_synthetic(&event);
    Some(event)
}

/// Post a key-down + key-up pair for `vk` with `flags` set. ⌃←/⌃→ use
/// CGEvents to retain Fn and numeric-pad flags; other keys use the virtual
/// HID keyboard when it carries the pair. The CGEvent path presses and
/// releases each modifier as a key of its own (see
/// [`symbolic_hotkey::post_keystroke`]).
fn post_key(vk: u16, flags: CGEventFlags) {
    if symbolic_hotkey::needs_arrow_flags(vk, flags) || !virtual_keyboard::tap(vk, flags) {
        symbolic_hotkey::post_keystroke(vk, flags);
    }
}

/// The keys a typed character can go down on: A, S, D. The unicode payload
/// decides the inserted character, so the key is only a placeholder.
const TYPED_TEXT_KEYS: [u16; 3] = [0x00, 0x01, 0x02];

/// Type an arbitrary unicode string, one key press per character, each
/// carrying its unicode payload via `CGEventKeyboardSetUnicodeString`.
///
/// The events are built and posted under the held-chord lock, on a key no
/// held chord keeps down: a key-up on a held key would end that hold early.
/// Every event is built before the first is posted.
pub(super) fn type_text(text: &str) {
    super::with_held_modifiers(|_| {
        let Some(vk) = typed_text_key() else {
            tracing::warn!("held chords keep every TypeText key down");
            return;
        };
        let Some(events) = text_events(text, vk) else {
            return;
        };
        for event in events {
            event.post(CGEventTapLocation::HID);
        }
    });
}

/// The first of [`TYPED_TEXT_KEYS`] no held chord keeps down. Only meaningful
/// under the held-chord lock, as [`held_key_down`] is.
fn typed_text_key() -> Option<u16> {
    TYPED_TEXT_KEYS.into_iter().find(|&vk| !held_key_down(vk))
}

/// A key-down and a key-up on `vk` for each character of `text`, as a
/// keyboard types it. The flags are cleared, so a modifier the user or a held
/// chord holds cannot turn a character into a shortcut.
fn text_events(text: &str, vk: u16) -> Option<Vec<CGEvent>> {
    let mut events = Vec::new();
    for ch in text.chars() {
        let s = ch.to_string();
        for phase in [KeyPhase::Down, KeyPhase::Up] {
            let event = key_event(vk, CGEventFlags::empty(), phase)?;
            event.set_string(&s);
            events.push(event);
        }
    }
    Some(events)
}

/// Press a key chord described by a `KeyCombo` modifier bitmask + virtual
/// keycode. Used by the workflow sequencer's `PressKey` step.
pub(super) fn press_combo(combo: &KeyCombo) {
    // Super is Command on macOS, so it selects a layout's Command layer too.
    let Some(vk) = key_for(combo.key(), combo.has_command() || combo.has_super()) else {
        tracing::warn!(
            usage = combo.key().code(),
            "shortcut usage has no macOS mapping"
        );
        return;
    };
    post_key(vk, combo_flags(combo));
}

/// The key that types `usage`'s character under the user's keyboard layout;
/// keys a layout never moves, and characters it types only with Shift or
/// Option, keep their US ANSI position (see [`keyboard_layout`]).
fn key_for(usage: KeyboardUsage, command: bool) -> Option<u16> {
    usage
        .ascii_char()
        .and_then(|ch| layout_key(ch, command))
        .or_else(|| hid_usage_to_macos(usage.code()))
}

/// Emit the physical-key edges whose shared ownership changed, preserving the
/// aggregate synthetic modifier state on every event.
pub(super) fn hold_keys(
    keys: &[HeldKey],
    phase: KeyPhase,
    mut modifiers: HeldModifiers,
) -> HeldModifiers {
    match phase {
        KeyPhase::Down => {
            for &key in keys {
                post_held_key(key, phase, &mut modifiers);
            }
        }
        KeyPhase::Up => {
            for &key in keys.iter().rev() {
                post_held_key(key, phase, &mut modifiers);
            }
        }
    }
    modifiers
}

fn post_held_key(key: HeldKey, phase: KeyPhase, modifiers: &mut HeldModifiers) {
    let Some((vk, flags)) = held_key_event(key, phase, modifiers) else {
        if let HeldKey::Key(usage) = key {
            tracing::warn!(
                usage = usage.code(),
                "held shortcut usage has no macOS mapping — edge ignored"
            );
        }
        return;
    };
    post_key_phase(vk, flags, phase);
}

/// The key each held chord key went down on, so its release lifts the same
/// key even if the keyboard layout changed while it was held.
static HELD_KEY_PRESSES: LazyLock<Mutex<HashMap<KeyboardUsage, u16>>> =
    LazyLock::new(Mutex::default);

fn held_key_event(
    key: HeldKey,
    phase: KeyPhase,
    modifiers: &mut HeldModifiers,
) -> Option<(u16, CGEventFlags)> {
    modifiers.set(key, phase == KeyPhase::Down);
    let vk = match key {
        HeldKey::Command => 0x37,
        HeldKey::Shift => 0x38,
        HeldKey::Alt => 0x3a,
        HeldKey::Control => 0x3b,
        HeldKey::Key(usage) => held_key(usage, phase, *modifiers)?,
    };
    Some((vk, held_modifier_flags(*modifiers)))
}

fn held_key(usage: KeyboardUsage, phase: KeyPhase, modifiers: HeldModifiers) -> Option<u16> {
    // The map only caches posted keys; a panic elsewhere leaves it consistent.
    let mut presses = HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let resolve = || key_for(usage, modifiers.contains(HeldKey::Command));
    match phase {
        KeyPhase::Down => {
            let vk = resolve()?;
            presses.insert(usage, vk);
            Some(vk)
        }
        KeyPhase::Up => presses.remove(&usage).or_else(resolve),
    }
}

/// Whether a held chord keeps the ordinary key `vk` down. Only meaningful
/// under the held-chord lock, which orders every held-key edge.
fn held_key_down(vk: u16) -> bool {
    HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .any(|&held| held == vk)
}

fn held_modifier_flags(modifiers: HeldModifiers) -> CGEventFlags {
    let mut flags = CGEventFlags::CGEventFlagNull;
    if modifiers.contains(HeldKey::Command) {
        flags |= CGEventFlags::CGEventFlagCommand;
    }
    if modifiers.contains(HeldKey::Shift) {
        flags |= CGEventFlags::CGEventFlagShift;
    }
    if modifiers.contains(HeldKey::Control) {
        flags |= CGEventFlags::CGEventFlagControl;
    }
    if modifiers.contains(HeldKey::Alt) {
        flags |= CGEventFlags::CGEventFlagAlternate;
    }
    flags
}

fn combo_flags(combo: &KeyCombo) -> CGEventFlags {
    let mut flags = CGEventFlags::CGEventFlagNull;
    if combo.has_command() || combo.has_super() {
        flags |= CGEventFlags::CGEventFlagCommand;
    }
    if combo.has_shift() {
        flags |= CGEventFlags::CGEventFlagShift;
    }
    if combo.has_control() {
        flags |= CGEventFlags::CGEventFlagControl;
    }
    if combo.has_option() {
        flags |= CGEventFlags::CGEventFlagAlternate;
    }
    flags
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

/// Post a media/system key event (play/pause, track navigation, volume).
///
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

/// Put the system to sleep via `pmset sleepnow` — sleep has no CGEvent
/// equivalent, and `pmset` performs the console user's sleep request
/// without privileges. Fire-and-forget; a spawn failure is logged. The
/// child is reaped on a detached thread so it can't linger as a zombie
/// in this long-running agent.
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
